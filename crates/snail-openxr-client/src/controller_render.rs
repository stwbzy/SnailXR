//! Draws the Touch Plus controllers of the controller guide: white and solid
//! in the hands, see-through for the one that shows the gesture.
//!
//! Only the piece of each eye where they are is drawn, on the pixel grid of
//! the whole eye. This module needs no OpenXR, so a test draws the same
//! picture on the PC; `android/controller_layer.rs` puts it in the frame.

use ash::vk;
use snail_core::touch_plus_buttons as buttons;
use snail_rendermodel::{self as rendermodel, Mat34, ResponseSource, Vertex};

use crate::glass_blur::{conj_quat, eye_view_proj_matrix, mul_mat4, rotate_quat};
use crate::overlay::{ControllerModel, ControllerPart, RigidPose, MAX_CONTROLLERS};

const VERTEX_SHADER: &[u8] = include_bytes!("../shaders/controller.vert.spv");
const FRAGMENT_SHADER: &[u8] = include_bytes!("../shaders/controller.frag.spv");
/// `[left, right]`, baked by `tools/rendermodels/touch_plus_model.py`.
const MESHES: [&[u8]; 2] = [
    include_bytes!("../../../assets/rendermodels/touch_plus/guide_left.snailrm"),
    include_bytes!("../../../assets/rendermodels/touch_plus/guide_right.snailrm"),
];
const PICTURES: [&[u8]; 2] = [
    include_bytes!("../../../assets/rendermodels/touch_plus/white_left.png"),
    include_bytes!("../../../assets/rendermodels/touch_plus/white_right.png"),
];
const DEPTH_FORMAT: vk::Format = vk::Format::D32_SFLOAT;
/// Pixels kept around the controllers.
const MARGIN: f32 = 4.0;
/// Where the light comes from, seen from the head (which may turn, not tilt).
const KEY: [f32; 3] = [-0.35, 0.8, 0.5];
const RIM: [f32; 3] = [0.8, 0.7, -1.6];

type Mat4 = [[f32; 4]; 4];
type Result<T> = std::result::Result<T, String>;

fn on<E: std::fmt::Display>(step: &'static str) -> impl Fn(E) -> String {
    move |error| format!("{step}: {error}")
}

/// One eye: where it is and its field of view, `[left, right, up, down]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Eye {
    pub(crate) pose: RigidPose,
    pub(crate) fov: [f32; 4],
}

/// The part of an eye that is drawn, in the corner of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Region {
    pub(crate) size: [u32; 2],
    pub(crate) eye: Eye,
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = v.iter().map(|c| c * c).sum::<f32>().sqrt().max(1e-9);
    v.map(|c| c / length)
}

fn unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Column-major, as the shader reads it.
fn columns(m: &Mat34) -> Mat4 {
    std::array::from_fn(|c| [m[0][c], m[1][c], m[2][c], if c == 3 { 1.0 } else { 0.0 }])
}

/// `room ← raw frame of the model`, scale included.
fn placed(model: &ControllerModel) -> Mat34 {
    let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
        .map(|axis| rotate_quat(model.pose.orientation, axis).map(|v| v * model.scale));
    let room_from_aim =
        std::array::from_fn(|r| [axes[0][r], axes[1][r], axes[2][r], model.pose.position[r]]);
    let aim_from_raw = rendermodel::rigid_inverse(&rendermodel::aim_in_raw(!model.right));
    rendermodel::mul(&room_from_aim, &aim_from_raw)
}

fn pressed(model: &ControllerModel, source: ResponseSource) -> f32 {
    let input = &model.input;
    let bit = |bit: u64| f32::from(u8::from(u64::from(input.buttons_pressed) & bit != 0));
    match source {
        ResponseSource::Trigger => unit(input.trigger),
        ResponseSource::Squeeze => unit(input.grip),
        ResponseSource::ThumbstickClick => bit(buttons::THUMBSTICK_CLICK),
        ResponseSource::ThumbstickX => unit((input.thumbstick[0] + 1.0) * 0.5),
        ResponseSource::ThumbstickY => unit((1.0 - input.thumbstick[1]) * 0.5),
        ResponseSource::ButtonX => bit(buttons::X),
        ResponseSource::ButtonY => bit(buttons::Y),
        ResponseSource::ButtonA => bit(buttons::A),
        ResponseSource::ButtonB => bit(buttons::B),
    }
}

/// The part of `eye` that `spheres` (centre and radius in the room) cover, or
/// `None` when it sees none. `raster` is the size of the whole eye and `most`
/// what the picture has room for.
fn region(
    eye: Eye,
    spheres: &[([f32; 3], f32)],
    raster: [u32; 2],
    most: [u32; 2],
) -> Option<Region> {
    let [left, right, up, down] = eye.fov.map(f32::tan);
    let mut low = [f32::MAX; 2];
    let mut high = [f32::MIN; 2];
    for &(centre, radius) in spheres {
        let from_eye: [f32; 3] = std::array::from_fn(|i| centre[i] - eye.pose.position[i]);
        let c = rotate_quat(conj_quat(eye.pose.orientation), from_eye);
        for (axis, (side, limits)) in [(c[0], [left, right]), (c[1], [down, up])]
            .into_iter()
            .enumerate()
        {
            let away = side.hypot(c[2]);
            let (mut a, mut b) = (limits[0], limits[1]);
            if away > radius {
                let middle = side.atan2(-c[2]);
                let half = (radius / away).asin();
                let edge = std::f32::consts::FRAC_PI_2 - 0.01;
                if middle - half > edge || middle + half < -edge {
                    // Behind the eye: it adds nothing.
                    (a, b) = (f32::MAX, f32::MIN);
                } else {
                    a = a.max((middle - half).max(-edge).tan());
                    b = b.min((middle + half).min(edge).tan());
                }
            }
            if a < b {
                low[axis] = low[axis].min(a);
                high[axis] = high[axis].max(b);
            }
        }
    }
    if low[0] >= high[0] || low[1] >= high[1] {
        return None;
    }
    // On the grid of the whole eye, so nothing crawls as the piece changes.
    let across = [right - left, up - down];
    let per = [0, 1].map(|i| raster[i] as f32 / across[i]);
    let grid = |tangent: f32, i: usize, round: fn(f32) -> f32, pad: f32| {
        let origin = if i == 0 { tangent - left } else { up - tangent };
        (round(origin * per[i]) + pad).clamp(0.0, raster[i] as f32)
    };
    let x = [
        grid(low[0], 0, f32::floor, -MARGIN),
        grid(high[0], 0, f32::ceil, MARGIN),
    ];
    let y = [
        grid(high[1], 1, f32::floor, -MARGIN),
        grid(low[1], 1, f32::ceil, MARGIN),
    ];
    let size = [x[1] - x[0], y[1] - y[0]];
    if size[0] < 1.0 || size[1] < 1.0 {
        return None;
    }
    Some(Region {
        size: [0, 1].map(|i| (size[i] as u32).min(most[i])),
        eye: Eye {
            pose: eye.pose,
            fov: [
                left + x[0] / per[0],
                left + x[1] / per[0],
                up - y[0] / per[1],
                up - y[1] / per[1],
            ]
            .map(f32::atan),
        },
    })
}

/// Push constants of one part, as in `controller.glsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct PartPush {
    clip_from_part: Mat4,
    eye: [f32; 3],
    lit: f32,
    key: [f32; 3],
    opacity: f32,
    rim: [f32; 3],
    flags: i32,
}

const PUSH_BYTES: usize = 112;
const _: () = assert!(size_of::<PartPush>() == PUSH_BYTES);

struct Part {
    responses: Vec<rendermodel::Response>,
    first: u32,
    count: u32,
    base: i32,
    lit: ControllerPart,
    menu: bool,
}

/// The meshes of one side.
struct Side {
    parts: Vec<Part>,
    /// Sphere around it at rest, in the raw frame.
    centre: [f32; 3],
    radius: f32,
}

/// Everything read from the assets: nothing here touches the GPU.
struct Meshes {
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
    sides: [Side; 2],
}

impl Meshes {
    fn read() -> Result<Self> {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut read = |blob: &[u8]| -> Result<Side> {
            let model = rendermodel::parse(blob)?;
            let mut low = [f32::MAX; 3];
            let mut high = [f32::MIN; 3];
            let mut parts = Vec::new();
            for component in model.components {
                for vertex in &component.vertices {
                    for i in 0..3 {
                        low[i] = low[i].min(vertex.position[i]);
                        high[i] = high[i].max(vertex.position[i]);
                    }
                }
                let lit = match component.name.as_str() {
                    "trigger" => ControllerPart::Trigger,
                    "button_grip" => ControllerPart::Grip,
                    "thumbstick" => ControllerPart::Stick,
                    "button_a" | "button_x" => ControllerPart::Low,
                    "button_b" | "button_y" => ControllerPart::High,
                    _ => ControllerPart::Menu,
                };
                parts.push(Part {
                    responses: component.responses,
                    first: indices.len() as u32,
                    count: component.indices.len() as u32,
                    base: vertices.len() as i32,
                    lit,
                    menu: lit == ControllerPart::Menu,
                });
                vertices.extend(component.vertices);
                indices.extend(component.indices);
            }
            let centre: [f32; 3] = std::array::from_fn(|i| (low[i] + high[i]) * 0.5);
            let radius = (0..3)
                .map(|i| (high[i] - centre[i]).powi(2))
                .sum::<f32>()
                .sqrt();
            Ok(Side {
                parts,
                centre,
                radius,
            })
        };
        let sides = [read(MESHES[0])?, read(MESHES[1])?];
        Ok(Self {
            vertices,
            indices,
            sides,
        })
    }

    fn sphere(&self, model: &ControllerModel) -> ([f32; 3], f32) {
        let side = &self.sides[usize::from(model.right)];
        (
            rendermodel::apply(&placed(model), side.centre),
            // A pressed button may stand out a little.
            side.radius * model.scale * 1.05,
        )
    }

    /// The parts of `model` for one eye, with what to push for each.
    fn pushes<'a>(
        &'a self,
        model: &ControllerModel,
        eye: Eye,
        light: [[f32; 3]; 2],
    ) -> impl Iterator<Item = (&'a Part, PartPush)> {
        let room = placed(model);
        let clip = eye_view_proj_matrix(eye.pose, eye.fov);
        let model = *model;
        // Undoes a rotation with a uniform scale; for a direction it leaves
        // the scale in, and `normalize` takes it out.
        let back = move |m: &Mat34, v: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|c| (0..3).map(|r| m[r][c] * v[r]).sum::<f32>())
        };
        self.sides[usize::from(model.right)]
            .parts
            .iter()
            .map(move |part| {
                let moved = part
                    .responses
                    .iter()
                    .fold(rendermodel::IDENTITY, |moved, response| {
                        rendermodel::mul(&moved, &response.delta(pressed(&model, response.source)))
                    });
                let at = rendermodel::mul(&room, &moved);
                let away = std::array::from_fn(|r| eye.pose.position[r] - at[r][3]);
                let scale = (model.scale * model.scale).max(1e-9);
                let menu = part.menu && !model.right;
                let push = PartPush {
                    clip_from_part: mul_mat4(clip, columns(&at)),
                    eye: back(&at, away).map(|v| v / scale),
                    lit: if part.menu && !menu {
                        0.0
                    } else {
                        unit(model.lit[part.lit as usize])
                    },
                    key: normalize(back(&at, light[0])),
                    opacity: unit(model.opacity),
                    rim: normalize(back(&at, light[1])),
                    flags: i32::from(model.right)
                        | i32::from(model.ghost) << 1
                        | i32::from(menu) << 2,
                };
                (part, push)
            })
    }
}

/// The light, turned with the head but never tilted.
fn light(eye: Eye) -> [[f32; 3]; 2] {
    let ahead = rotate_quat(eye.pose.orientation, [0.0, 0.0, -1.0]);
    let flat = normalize([ahead[0], 0.0, ahead[2] - 1e-6]);
    [KEY, RIM].map(|v| {
        normalize([
            -flat[2] * v[0] - flat[0] * v[2],
            v[1],
            flat[0] * v[0] - flat[2] * v[2],
        ])
    })
}

/// A grey picture with its smaller copies, one after another.
fn picture(png: &[u8]) -> Result<(u32, Vec<Vec<u8>>)> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .map_err(on("read controller picture"))?;
    let mut top = vec![0; reader.output_buffer_size().unwrap_or(0)];
    let info = reader
        .next_frame(&mut top)
        .map_err(on("read controller picture"))?;
    let (mut side, grey) = (info.width, png::ColorType::Grayscale);
    if info.height != side || !side.is_power_of_two() || info.color_type != grey {
        return Err("read controller picture: not a square grey one".into());
    }
    let whole = side;
    let mut levels = vec![top];
    while side > 1 {
        let above = &levels[levels.len() - 1];
        let (wide, half) = (side as usize, side as usize / 2);
        let next = (0..half * half)
            .map(|i| {
                let (x, y) = (i % half * 2, i / half * 2);
                let sum: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                    .map(|(dx, dy)| u32::from(above[(y + dy) * wide + x + dx]))
                    .iter()
                    .sum();
                ((sum + 2) / 4) as u8
            })
            .collect();
        levels.push(next);
        side /= 2;
    }
    Ok((whole, levels))
}

/// What is made on the device, destroyed together.
struct Objects {
    device: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    buffers: Vec<vk::Buffer>,
    memories: Vec<vk::DeviceMemory>,
    framebuffers: Vec<vk::Framebuffer>,
    passes: Vec<vk::RenderPass>,
    samplers: Vec<vk::Sampler>,
    set_layouts: Vec<vk::DescriptorSetLayout>,
    pools: Vec<vk::DescriptorPool>,
    layouts: Vec<vk::PipelineLayout>,
    pipelines: Vec<vk::Pipeline>,
}

impl Drop for Objects {
    fn drop(&mut self) {
        let d = &self.device;
        // SAFETY: the owner waited for the GPU; everything is of `device`.
        unsafe {
            for &it in &self.pipelines {
                d.destroy_pipeline(it, None);
            }
            for &it in &self.layouts {
                d.destroy_pipeline_layout(it, None);
            }
            for &it in &self.pools {
                d.destroy_descriptor_pool(it, None);
            }
            for &it in &self.set_layouts {
                d.destroy_descriptor_set_layout(it, None);
            }
            for &it in &self.samplers {
                d.destroy_sampler(it, None);
            }
            for &it in &self.framebuffers {
                d.destroy_framebuffer(it, None);
            }
            for &it in &self.passes {
                d.destroy_render_pass(it, None);
            }
            for &it in &self.views {
                d.destroy_image_view(it, None);
            }
            for &it in &self.images {
                d.destroy_image(it, None);
            }
            for &it in &self.buffers {
                d.destroy_buffer(it, None);
            }
            // Freeing unmaps.
            for &it in &self.memories {
                d.free_memory(it, None);
            }
        }
    }
}

impl Objects {
    /// Memory of the first kind in `wanted` that the device has.
    fn allocate(
        &mut self,
        needs: vk::MemoryRequirements,
        wanted: &[vk::MemoryPropertyFlags],
    ) -> Result<vk::DeviceMemory> {
        let kind = wanted
            .iter()
            .find_map(|&flags| {
                (0..self.memory.memory_type_count).find(|&i| {
                    needs.memory_type_bits & (1 << i) != 0
                        && self.memory.memory_types[i as usize]
                            .property_flags
                            .contains(flags)
                })
            })
            .ok_or("allocate controller memory: no such memory")?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind);
        // SAFETY: a plain allocation of a type the device has.
        let memory = unsafe { self.device.allocate_memory(&info, None) }
            .map_err(on("allocate controller memory"))?;
        self.memories.push(memory);
        Ok(memory)
    }

    /// A buffer that starts with `data`.
    fn buffer(&mut self, data: &[u8], usage: vk::BufferUsageFlags) -> Result<vk::Buffer> {
        let info = vk::BufferCreateInfo::default()
            .size(data.len() as u64)
            .usage(usage);
        // SAFETY: complete structures on a live device; the buffer is kept for
        // `Drop` before anything else can fail, and the memory holds `data`.
        unsafe {
            let buffer = self
                .device
                .create_buffer(&info, None)
                .map_err(on("create controller buffer"))?;
            self.buffers.push(buffer);
            let needs = self.device.get_buffer_memory_requirements(buffer);
            let host =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let memory = self.allocate(needs, &[host])?;
            self.device
                .bind_buffer_memory(buffer, memory, 0)
                .map_err(on("bind controller buffer"))?;
            let to = self
                .device
                .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                .map_err(on("map controller buffer"))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast::<u8>(), data.len());
            self.device.unmap_memory(memory);
            Ok(buffer)
        }
    }

    fn image(&mut self, info: &vk::ImageCreateInfo<'_>, lazy: bool) -> Result<vk::Image> {
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        // SAFETY: as in `buffer`.
        unsafe {
            let image = self
                .device
                .create_image(info, None)
                .map_err(on("create controller image"))?;
            self.images.push(image);
            let needs = self.device.get_image_memory_requirements(image);
            // What only lives inside the pass stays in the tiles of the GPU.
            let tiles = local | vk::MemoryPropertyFlags::LAZILY_ALLOCATED;
            let memory = self.allocate(needs, &[if lazy { tiles } else { local }, local])?;
            self.device
                .bind_image_memory(image, memory, 0)
                .map_err(on("bind controller image"))?;
            Ok(image)
        }
    }

    fn view(
        &mut self,
        image: vk::Image,
        kind: vk::ImageViewType,
        format: vk::Format,
        range: vk::ImageSubresourceRange,
    ) -> Result<vk::ImageView> {
        let info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(kind)
            .format(format)
            .subresource_range(range);
        // SAFETY: the image is live and has what the range names.
        let view = unsafe { self.device.create_image_view(&info, None) }
            .map_err(on("create controller view"))?;
        self.views.push(view);
        Ok(view)
    }

    /// Four samples, resolved into the picture; depth stays in the pass.
    fn pass(
        &mut self,
        format: vk::Format,
        samples: vk::SampleCountFlags,
    ) -> Result<vk::RenderPass> {
        let attachment = |format, samples, store, last| {
            vk::AttachmentDescription::default()
                .format(format)
                .samples(samples)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(store)
                .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(last)
        };
        let to_color = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        let to_depth = vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
        let one = vk::SampleCountFlags::TYPE_1;
        let (keep, drop) = (
            vk::AttachmentStoreOp::STORE,
            vk::AttachmentStoreOp::DONT_CARE,
        );
        let attachments = [
            attachment(format, samples, drop, to_color),
            attachment(DEPTH_FORMAT, samples, drop, to_depth),
            attachment(format, one, keep, to_color).load_op(vk::AttachmentLoadOp::DONT_CARE),
        ];
        let at = |attachment, layout| vk::AttachmentReference { attachment, layout };
        let color = [at(0, to_color)];
        let depth = at(1, to_depth);
        let resolved = [at(2, to_color)];
        let subpass = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color)
            .depth_stencil_attachment(&depth)
            .resolve_attachments(&resolved)];
        // Both eyes use the same samples and depth, one after the other.
        let stages = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
            | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS;
        let writes = vk::AccessFlags::COLOR_ATTACHMENT_WRITE
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE;
        let wait = [vk::SubpassDependency {
            src_subpass: vk::SUBPASS_EXTERNAL,
            dst_subpass: 0,
            src_stage_mask: stages,
            dst_stage_mask: stages,
            src_access_mask: writes,
            dst_access_mask: writes | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
            dependency_flags: vk::DependencyFlags::empty(),
        }];
        let info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpass)
            .dependencies(&wait);
        // SAFETY: a complete structure on a live device.
        let pass = unsafe { self.device.create_render_pass(&info, None) }
            .map_err(on("create controller pass"))?;
        self.passes.push(pass);
        Ok(pass)
    }

    /// The pipelines that write the depth of a controller and then its colour.
    fn programs(
        &mut self,
        layout: vk::PipelineLayout,
        pass: vk::RenderPass,
        samples: vk::SampleCountFlags,
    ) -> Result<[vk::Pipeline; 2]> {
        let read = |spirv: &[u8]| {
            ash::util::read_spv(&mut std::io::Cursor::new(spirv))
                .map_err(on("read controller shader"))
        };
        let code = [read(VERTEX_SHADER)?, read(FRAGMENT_SHADER)?];
        let mut modules = [vk::ShaderModule::null(); 2];
        let mut made = Ok(());
        for (module, code) in modules.iter_mut().zip(&code) {
            let info = vk::ShaderModuleCreateInfo::default().code(code);
            // SAFETY: the module is the checked-in, validated SPIR-V.
            match unsafe { self.device.create_shader_module(&info, None) } {
                Ok(new) => *module = new,
                Err(error) => made = Err(on("create controller shader")(error)),
            }
        }
        let stage = |stage, module| {
            vk::PipelineShaderStageCreateInfo::default()
                .stage(stage)
                .module(module)
                .name(c"main")
        };
        let stages = [
            stage(vk::ShaderStageFlags::VERTEX, modules[0]),
            stage(vk::ShaderStageFlags::FRAGMENT, modules[1]),
        ];
        let binding = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: size_of::<Vertex>() as u32,
            input_rate: vk::VertexInputRate::VERTEX,
        }];
        let three = vk::Format::R32G32B32_SFLOAT;
        let attributes = [(three, 0), (three, 12), (vk::Format::R32G32_SFLOAT, 24)];
        let attributes: Vec<_> = (0..)
            .zip(attributes)
            .map(
                |(location, (format, offset))| vk::VertexInputAttributeDescription {
                    location,
                    binding: 0,
                    format,
                    offset,
                },
            )
            .collect();
        let vertex = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&binding)
            .vertex_attribute_descriptions(&attributes);
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples =
            vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(samples);
        let depth = [true, false].map(|write| {
            vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(true)
                .depth_write_enable(write)
                .depth_compare_op(vk::CompareOp::LESS_OR_EQUAL)
        });
        // Premultiplied, over what is there.
        let over = vk::BlendFactor::ONE_MINUS_SRC_ALPHA;
        let masks = [
            vk::ColorComponentFlags::empty(),
            vk::ColorComponentFlags::RGBA,
        ]
        .map(|mask| {
            [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(over)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(over)
                .color_write_mask(mask)]
        });
        let blends =
            [0, 1].map(|i| vk::PipelineColorBlendStateCreateInfo::default().attachments(&masks[i]));
        let dynamic = vk::PipelineDynamicStateCreateInfo::default()
            .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
        let infos = [0, 1].map(|i| {
            vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages[..=i])
                .vertex_input_state(&vertex)
                .input_assembly_state(&assembly)
                .viewport_state(&viewport)
                .rasterization_state(&raster)
                .multisample_state(&samples)
                .depth_stencil_state(&depth[i])
                .color_blend_state(&blends[i])
                .dynamic_state(&dynamic)
                .layout(layout)
                .render_pass(pass)
        });
        let pipelines = made.and_then(|()| {
            // SAFETY: complete structures that outlive the call.
            unsafe {
                self.device
                    .create_graphics_pipelines(vk::PipelineCache::null(), &infos, None)
            }
            .map_err(|(_, error)| on("create controller pipeline")(error))
        });
        for module in modules {
            // SAFETY: nothing uses the modules once the pipelines are made.
            unsafe { self.device.destroy_shader_module(module, None) };
        }
        let pipelines = pipelines?;
        self.pipelines.extend(&pipelines);
        Ok([pipelines[0], pipelines[1]])
    }
}

/// The device a [`Painter`] works on.
pub(crate) struct Gpu<'a> {
    pub(crate) device: &'a ash::Device,
    pub(crate) memory: vk::PhysicalDeviceMemoryProperties,
    pub(crate) limits: vk::PhysicalDeviceLimits,
}

/// Draws controllers into pictures it is given.
pub(crate) struct Painter {
    meshes: Meshes,
    size: [u32; 2],
    pass: vk::RenderPass,
    layout: vk::PipelineLayout,
    programs: [vk::Pipeline; 2],
    set: vk::DescriptorSet,
    vertices: vk::Buffer,
    indices: vk::Buffer,
    targets: Vec<vk::Framebuffer>,
    texture: vk::Image,
    /// Picture data waiting to be copied by the next commands.
    upload: Option<(vk::Buffer, Vec<vk::BufferImageCopy>)>,
    objects: Objects,
}

impl Painter {
    /// For pictures of `size`: `images` are their layers, in the order that
    /// [`Self::record`] counts them. The caller keeps the images alive, and
    /// the GPU idle when this is dropped.
    pub(crate) fn new(
        gpu: &Gpu<'_>,
        format: vk::Format,
        size: [u32; 2],
        images: &[(vk::Image, u32)],
    ) -> Result<Self> {
        let meshes = Meshes::read()?;
        let mut objects = Objects {
            device: gpu.device.clone(),
            memory: gpu.memory,
            images: Vec::new(),
            views: Vec::new(),
            buffers: Vec::new(),
            memories: Vec::new(),
            framebuffers: Vec::new(),
            passes: Vec::new(),
            samplers: Vec::new(),
            set_layouts: Vec::new(),
            pools: Vec::new(),
            layouts: Vec::new(),
            pipelines: Vec::new(),
        };
        let d = gpu.device;
        let both =
            gpu.limits.framebuffer_color_sample_counts & gpu.limits.framebuffer_depth_sample_counts;
        let samples = if both.contains(vk::SampleCountFlags::TYPE_4) {
            vk::SampleCountFlags::TYPE_4
        } else {
            // The specification promises four; without them, this would need
            // another pass.
            return Err("create controller pass: four samples are unavailable".into());
        };
        let pass = objects.pass(format, samples)?;

        let layer = |aspect_mask, base_array_layer| vk::ImageSubresourceRange {
            aspect_mask,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer,
            layer_count: 1,
        };
        let flat = vk::ImageViewType::TYPE_2D;
        let mut scratch = |format, usage, aspect| -> Result<vk::ImageView> {
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(format)
                .extent(vk::Extent3D {
                    width: size[0],
                    height: size[1],
                    depth: 1,
                })
                .mip_levels(1)
                .array_layers(1)
                .samples(samples)
                .usage(usage | vk::ImageUsageFlags::TRANSIENT_ATTACHMENT);
            let image = objects.image(&info, true)?;
            objects.view(image, flat, format, layer(aspect, 0))
        };
        let color = scratch(
            format,
            vk::ImageUsageFlags::COLOR_ATTACHMENT,
            vk::ImageAspectFlags::COLOR,
        )?;
        let depth = scratch(
            DEPTH_FORMAT,
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
            vk::ImageAspectFlags::DEPTH,
        )?;
        let mut targets = Vec::new();
        for &(image, index) in images {
            let resolved = objects.view(
                image,
                flat,
                format,
                layer(vk::ImageAspectFlags::COLOR, index),
            )?;
            let views = [color, depth, resolved];
            let info = vk::FramebufferCreateInfo::default()
                .render_pass(pass)
                .attachments(&views)
                .width(size[0])
                .height(size[1])
                .layers(1);
            // SAFETY: the views fit the pass and the size.
            let target = unsafe { d.create_framebuffer(&info, None) }
                .map_err(on("create controller framebuffer"))?;
            objects.framebuffers.push(target);
            targets.push(target);
        }

        let vertices: Vec<u8> = meshes
            .vertices
            .iter()
            .flat_map(|v| v.position.into_iter().chain(v.normal).chain(v.uv))
            .flat_map(f32::to_ne_bytes)
            .collect();
        let indices: Vec<u8> = meshes
            .indices
            .iter()
            .flat_map(|i| i.to_ne_bytes())
            .collect();
        let vertices = objects.buffer(&vertices, vk::BufferUsageFlags::VERTEX_BUFFER)?;
        let indices = objects.buffer(&indices, vk::BufferUsageFlags::INDEX_BUFFER)?;

        // Both pictures in one image, a layer each.
        let mut bytes = Vec::new();
        let mut copies = Vec::new();
        let mut whole = 0;
        for (side, png) in (0..).zip(PICTURES) {
            let (width, levels) = picture(png)?;
            if side > 0 && width != whole {
                return Err("read controller picture: two sizes".into());
            }
            whole = width;
            for (level, pixels) in (0..).zip(levels) {
                copies.push(vk::BufferImageCopy {
                    buffer_offset: bytes.len() as u64,
                    image_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: level,
                        base_array_layer: side,
                        layer_count: 1,
                    },
                    image_extent: vk::Extent3D {
                        width: width >> level,
                        height: width >> level,
                        depth: 1,
                    },
                    ..Default::default()
                });
                bytes.extend(pixels);
                bytes.resize(bytes.len().next_multiple_of(4), 0);
            }
        }
        let grey = vk::Format::R8_UNORM;
        let levels = whole.trailing_zeros() + 1;
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(grey)
            .extent(vk::Extent3D {
                width: whole,
                height: whole,
                depth: 1,
            })
            .mip_levels(levels)
            .array_layers(2)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
        let texture = objects.image(&info, false)?;
        let seen = objects.view(
            texture,
            vk::ImageViewType::TYPE_2D_ARRAY,
            grey,
            vk::ImageSubresourceRange {
                level_count: levels,
                layer_count: 2,
                ..layer(vk::ImageAspectFlags::COLOR, 0)
            },
        )?;
        let staging = objects.buffer(&bytes, vk::BufferUsageFlags::TRANSFER_SRC)?;

        let edge = vk::SamplerAddressMode::CLAMP_TO_EDGE;
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
            // Four samples a pixel can take a little more detail.
            .mip_lod_bias(-0.5)
            .max_lod(vk::LOD_CLAMP_NONE)
            .address_mode_u(edge)
            .address_mode_v(edge)
            .address_mode_w(edge);
        let texture_kind = vk::DescriptorType::COMBINED_IMAGE_SAMPLER;
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(texture_kind)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        // SAFETY: complete structures on a live device; each object is kept
        // for `Drop` as soon as it exists.
        let (set, layout) = unsafe {
            let sampler = d
                .create_sampler(&info, None)
                .map_err(on("create controller sampler"))?;
            objects.samplers.push(sampler);
            let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
            let set_layout = [d
                .create_descriptor_set_layout(&info, None)
                .map_err(on("create controller set layout"))?];
            objects.set_layouts.extend(set_layout);
            let sizes = [vk::DescriptorPoolSize {
                ty: texture_kind,
                descriptor_count: 1,
            }];
            let info = vk::DescriptorPoolCreateInfo::default()
                .max_sets(1)
                .pool_sizes(&sizes);
            let pool = d
                .create_descriptor_pool(&info, None)
                .map_err(on("create controller pool"))?;
            objects.pools.push(pool);
            let info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(pool)
                .set_layouts(&set_layout);
            let set = d
                .allocate_descriptor_sets(&info)
                .map_err(on("allocate controller set"))?[0];
            let image = [vk::DescriptorImageInfo {
                sampler,
                image_view: seen,
                image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            }];
            let write = [vk::WriteDescriptorSet::default()
                .dst_set(set)
                .descriptor_type(texture_kind)
                .image_info(&image)];
            d.update_descriptor_sets(&write, &[]);
            let push = [vk::PushConstantRange {
                stage_flags: vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                offset: 0,
                size: PUSH_BYTES as u32,
            }];
            let info = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&set_layout)
                .push_constant_ranges(&push);
            let layout = d
                .create_pipeline_layout(&info, None)
                .map_err(on("create controller layout"))?;
            objects.layouts.push(layout);
            (set, layout)
        };
        let programs = objects.programs(layout, pass, samples)?;
        Ok(Self {
            meshes,
            size,
            pass,
            layout,
            programs,
            set,
            vertices,
            indices,
            targets,
            texture,
            upload: Some((staging, copies)),
            objects,
        })
    }

    /// The part of each eye to draw, or `None` when neither sees a
    /// controller. `raster` is the size of the whole eye.
    pub(crate) fn regions(
        &self,
        models: &[ControllerModel],
        eyes: [Eye; 2],
        raster: [u32; 2],
    ) -> Option<[Region; 2]> {
        let spheres: Vec<_> = shown(models).map(|m| self.meshes.sphere(m)).collect();
        let found = eyes.map(|eye| region(eye, &spheres, raster, self.size));
        // An eye that sees none still needs a picture: the smallest.
        let empty = |i: usize| Region {
            size: [1, 1],
            eye: eyes[i],
        };
        match found {
            [None, None] => None,
            [left, right] => Some([left.unwrap_or(empty(0)), right.unwrap_or(empty(1))]),
        }
    }

    /// Draws `models` as `region` sees them into the picture `target`.
    ///
    /// # Safety
    /// `commands` is being recorded, for the queue family of the images, and
    /// nothing else uses this painter's objects until it has run.
    pub(crate) unsafe fn record(
        &mut self,
        commands: vk::CommandBuffer,
        target: usize,
        region: Region,
        models: &[ControllerModel],
        head: Eye,
    ) {
        if let Some((staging, copies)) = self.upload.take() {
            // SAFETY: the caller's contract; the copies fit the image.
            unsafe { self.fill_texture(commands, staging, &copies) };
        }
        let mut order: Vec<&ControllerModel> = shown(models).collect();
        // Solid ones first, then the see-through ones from far to near.
        let away = |m: &ControllerModel| {
            (0..3)
                .map(|i| (m.pose.position[i] - region.eye.pose.position[i]).powi(2))
                .sum::<f32>()
        };
        order.sort_by(|a, b| {
            (a.ghost, away(b))
                .partial_cmp(&(b.ghost, away(a)))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let light = light(head);
        let area = vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent: vk::Extent2D {
                width: region.size[0],
                height: region.size[1],
            },
        };
        let clear = [
            vk::ClearValue::default(),
            vk::ClearValue {
                depth_stencil: vk::ClearDepthStencilValue {
                    depth: 1.0,
                    stencil: 0,
                },
            },
        ];
        let begin = vk::RenderPassBeginInfo::default()
            .render_pass(self.pass)
            .framebuffer(self.targets[target])
            .render_area(area)
            .clear_values(&clear);
        let viewport = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: region.size[0] as f32,
            height: region.size[1] as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        let d = &self.objects.device;
        let graphics = vk::PipelineBindPoint::GRAPHICS;
        let stages = vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
        // SAFETY: the caller's contract; every handle is this painter's.
        unsafe {
            d.cmd_begin_render_pass(commands, &begin, vk::SubpassContents::INLINE);
            d.cmd_set_viewport(commands, 0, &viewport);
            d.cmd_set_scissor(commands, 0, &[area]);
            d.cmd_bind_descriptor_sets(commands, graphics, self.layout, 0, &[self.set], &[]);
            d.cmd_bind_vertex_buffers(commands, 0, &[self.vertices], &[0]);
            d.cmd_bind_index_buffer(commands, self.indices, 0, vk::IndexType::UINT16);
            for model in order {
                // The depth of the whole controller first: only its nearest
                // surface shows, and its insides stay out of sight.
                for program in self.programs {
                    d.cmd_bind_pipeline(commands, graphics, program);
                    for (part, push) in self.meshes.pushes(model, region.eye, light) {
                        let bytes = std::slice::from_raw_parts(
                            std::ptr::from_ref(&push).cast::<u8>(),
                            PUSH_BYTES,
                        );
                        d.cmd_push_constants(commands, self.layout, stages, 0, bytes);
                        d.cmd_draw_indexed(commands, part.count, 1, part.first, part.base, 0);
                    }
                }
            }
            d.cmd_end_render_pass(commands);
        }
    }

    /// # Safety
    /// As [`Self::record`].
    unsafe fn fill_texture(
        &self,
        commands: vk::CommandBuffer,
        staging: vk::Buffer,
        copies: &[vk::BufferImageCopy],
    ) {
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: vk::REMAINING_MIP_LEVELS,
            base_array_layer: 0,
            layer_count: vk::REMAINING_ARRAY_LAYERS,
        };
        let (new, to, read) = (
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        );
        let turn = |from, layout, before, after| {
            [vk::ImageMemoryBarrier::default()
                .image(self.texture)
                .subresource_range(range)
                .old_layout(from)
                .new_layout(layout)
                .src_access_mask(before)
                .dst_access_mask(after)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)]
        };
        let (top, transfer, fragment) = (
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        );
        let write = vk::AccessFlags::TRANSFER_WRITE;
        let first = turn(new, to, vk::AccessFlags::empty(), write);
        let then = turn(to, read, write, vk::AccessFlags::SHADER_READ);
        let none = vk::DependencyFlags::empty();
        let d = &self.objects.device;
        // SAFETY: the caller's contract; the copies fit the buffer and image.
        unsafe {
            d.cmd_pipeline_barrier(commands, top, transfer, none, &[], &[], &first);
            d.cmd_copy_buffer_to_image(commands, staging, self.texture, to, copies);
            d.cmd_pipeline_barrier(commands, transfer, fragment, none, &[], &[], &then);
        }
    }
}

/// The controllers worth drawing.
fn shown(models: &[ControllerModel]) -> impl Iterator<Item = &ControllerModel> {
    models.iter().take(MAX_CONTROLLERS).filter(|m| {
        m.opacity > 0.004
            && m.scale.is_finite()
            && m.scale > 0.01
            && m.pose.position.iter().all(|v| v.is_finite())
            && m.pose.orientation.iter().all(|v| v.is_finite())
    })
}

#[cfg(test)]
#[path = "controller_render_tests.rs"]
mod tests;
