//! Vulkan side of the headset synthesis of SSW (plan PR-8, RFC-0007 §1,
//! ADR-0011).
//!
//! [`SswWarpProgram`] replaces the decoded→swapchain blit on refreshes
//! without a new real frame: it draws, per eye, one quad per motion block
//! whose corners move by `ratio` times the mean vector of the adjacent
//! confident blocks (certainly static blocks, such as text, stay in place), sampling the frame on screen where each corner came
//! from. The mesh is generated in the vertex shader from `gl_VertexIndex` and
//! the field (one `u32` per block) is the only per-frame upload. A last
//! full-eye quad behind the mesh keeps the original pixels wherever the mesh
//! does not land, so the output matches `snail_ssw::mesh_warp` (the CPU
//! reference), which the PC test checks on the host GPU.
//!
//! The program never waits on the GPU: the caller records into its own
//! command buffer for a swapchain image whose previous submission is done.
//! There is no OpenXR and no logging here, so the PC test runs the same code.

use std::fmt;
use std::io::Cursor;

use ash::vk;
use snail_core::FoveationParams;
use snail_ssw::{
    anchor_mask, EyeIntrinsics, EyeLens, FieldShape, HandField, MotionField, Quat, Rigid,
    WireDepth, MAX_GRID_DIM, WIRE_DEPTH_TOP, WIRE_MAX_INVERSE,
};

const VERTEX_SPV: &[u8] = include_bytes!("../shaders/ssw_warp.vert.spv");
const FRAGMENT_SPV: &[u8] = include_bytes!("../shaders/ssw_warp.frag.spv");
/// Full-eye quad of the present pass (plan COLOR_10BIT_QUALITY_PLAN.md, C3).
const PRESENT_VERTEX_SPV: &[u8] = include_bytes!("../shaders/present.vert.spv");
const DEPTH_FORMAT: vk::Format = vk::Format::D16_UNORM;
/// Largest field: two eyes of 160×160 blocks, one word each.
const MAX_FIELD_WORDS: usize = 2 * MAX_GRID_DIM as usize * MAX_GRID_DIM as usize;
/// Packed 1-byte-per-block previous-frame depth for Tier 2 temporal inpainting.
const MAX_PREV_DEPTH_WORDS: usize = MAX_FIELD_WORDS.div_ceil(4) + 4;
const TOTAL_SSBO_WORDS: usize = MAX_FIELD_WORDS + MAX_PREV_DEPTH_WORDS;
const FIELD_BYTES: u64 = (TOTAL_SSBO_WORDS * 4) as u64;
/// Offset of the `WarpExtra` std140 UBO inside each slot buffer (256-byte aligned,
/// meeting Vulkan's worst-case `minUniformBufferOffsetAlignment`).
const EXTRA_OFFSET: u64 = FIELD_BYTES.div_ceil(256) * 256;
const EXTRA_BYTES: u64 = std::mem::size_of::<WarpExtraGpu>() as u64;
const SLOT_BUFFER_BYTES: u64 = EXTRA_OFFSET + EXTRA_BYTES;
/// One range for both stages: the mesh block (bytes 0..48), `uint flags`
/// (48), the eye's `vec4 fov` (64), its tangents (80) and how it moved (96).
const PUSH_BYTES: usize = 112;
const FLAGS_OFFSET: usize = 48;
/// `flags`: dither the final write, sample with Catmull-Rom, V3 depth-cut +
/// 3-tier inpainting, and valid temporal ¼-res history cache.
const FLAG_DITHER: u32 = 1;
const FLAG_SHARP: u32 = 2;
const FLAG_INPAINT: u32 = 4;
const FLAG_HIST_VALID: u32 = 8;
const FOV_OFFSET: usize = 64;
const HEAD_OFFSET: usize = 80;

/// Per-eye std140 payload matching `struct EyeExtra` in `ssw_warp.{vert,frag}`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct EyeExtraGpu {
    other_src_rect: [f32; 4],
    other_fov: [f32; 4],
    other_tan_lrud: [f32; 4],
    other_shift: [f32; 4],
    hist_src_rect: [f32; 4],
    hist_shift: [f32; 4],
    hist_rot: [f32; 4],
    stick_rot: [f32; 4],
    meta: [u32; 4],
}

/// std140 uniform block matching `WarpExtra` in `ssw_warp.{vert,frag}` (288 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct WarpExtraGpu {
    eye: [EyeExtraGpu; 2],
}
/// Centre and edge ratios that leave the eye linear.
const LINEAR_FOV: [f32; 4] = [0.5, 0.5, 1.0, 1.0];
const COLOR_LAYER_RANGE: fn(u32) -> vk::ImageSubresourceRange = |layer| vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: layer,
    layer_count: 1,
};

/// A Vulkan failure with the step that failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WarpError {
    step: &'static str,
    detail: String,
}

impl WarpError {
    fn new(step: &'static str, detail: impl fmt::Display) -> Self {
        Self {
            step,
            detail: detail.to_string(),
        }
    }
}

impl fmt::Display for WarpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SSW warp: {}: {}", self.step, self.detail)
    }
}

impl std::error::Error for WarpError {}

/// The frame on screen, as the blit would read it.
#[derive(Clone, Copy)]
pub(crate) struct WarpSource {
    /// Monotonic allocation ID of `image` (prevents `vk::Image` handle ABA).
    pub(crate) source_id: u64,
    /// Monotonic per-frame revision (distinguishes new frames even when `image`
    /// is recycled from a buffer pool with the same `source_id`).
    pub(crate) frame_revision: u64,
    /// Side-by-side image in `TRANSFER_SRC_OPTIMAL`; it is left that way.
    pub(crate) image: vk::Image,
    /// 2D color view of `image`, owned by the caller for the submission's lifetime.
    pub(crate) image_view: vk::ImageView,
    /// Its size.
    pub(crate) extent: vk::Extent2D,
    /// `[x0, x1)` of each eye inside the image.
    pub(crate) eye_x: [(i32, i32); 2],
    /// Warp of the eyes (foveated encoding); the output is linear again.
    pub(crate) foveation: Option<FoveationParams>,
}

/// V3 depth-cut, stereo/temporal disocclusion inpainting, and Reflex-2
/// local stick-turn rotation options.
#[derive(Clone, Copy, Debug)]
pub(crate) struct V3Shift {
    /// Inter-pupillary distance in metres (for Tier 1 other-eye reprojection).
    pub(crate) ipd_m: f32,
    /// Inverse-depth discontinuity threshold in `1/m` (`0.0` disables depth-cut/inpaint).
    pub(crate) depth_cut_threshold: f32,
    /// Occlusion gate tolerance in `1/m` for other-eye and temporal history.
    pub(crate) depth_gate_tolerance: f32,
    /// Per-eye Rodrigues axis*angle rotation in frame view axes (Reflex-2 stick-turn).
    pub(crate) stick_rotation: [[f32; 3]; 2],
    /// World-space eye positions and orientations of the source frame (enables
    /// Tier 2 ¼-res temporal history cache across frames).
    pub(crate) source_eyes: Option<([[f32; 3]; 2], [Quat; 2])>,
    /// When `true` and `ratio <= 0.0` (Reflex-2 real-frame warp), steers hand
    /// blocks directly to live controller poses while zeroing scene flow vectors.
    pub(crate) direct_hands: bool,
}

/// Depth of the frame on screen and how the eyes moved since it appeared.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeadShift<'a> {
    pub(crate) depth: &'a WireDepth,
    /// Tangents of each eye: left, right, up, down (left and down negative).
    pub(crate) tan: [[f32; 4]; 2],
    /// Metres, in the view axes of the frame.
    pub(crate) moved: [[f32; 3]; 2],
    pub(crate) hands: Option<HandShift<'a>>,
    pub(crate) v3: Option<V3Shift>,
}

/// The hands of the frame on screen and where their controllers went.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HandShift<'a> {
    pub(crate) field: &'a HandField,
    /// Head the frame was rendered from, and the distance between its eyes.
    pub(crate) head: (Rigid, f32),
    /// Grips the hands of the frame were drawn with, and the ones for this refresh.
    /// `None`: not tracked, the hand moves like the rest of the field.
    pub(crate) grips: [Option<[Rigid; 2]>; 2],
}

/// Largest vector that fits in a word, in wire units.
const WORD_REACH: f32 = 511.0;

/// A block of the vertex shader: what the field says of it.
fn field_word(vector: [i32; 2], confidence: u8, anchor: bool) -> u32 {
    let [dx, dy] = vector.map(|v| (v & 0x3ff) as u32);
    (dx & 0xff)
        | (dy & 0xff) << 8
        | u32::from(confidence) << 16
        | u32::from(anchor) << 18
        | (dx >> 8) << 27
        | (dy >> 8) << 29
}

/// Bit of the blocks that stay in place.
const ANCHOR: u32 = 1 << 18;
/// Bit of the blocks of a hand, drawn over what is about as near.
const HAND: u32 = 1 << 31;

/// ... and its depth.
fn depth_word(level: u8, attached: bool) -> u32 {
    u32::from(level) << 19 | u32::from(attached) << 26
}

/// Rewrites the blocks of the hands: they go where the controllers went, in front
/// at their own depth, and pull the blocks around like any that moves.
///
/// When `direct` is `true` (Reflex-2 real-frame warp with `ratio = 0`), writes
/// the raw pixel displacement (`slip_ratio = 0.0`) so the shader runs with
/// `effective_ratio = 1.0` over zeroed scene vectors.
fn steer_words(
    words: &mut [u32],
    hands: &HandShift<'_>,
    tan: &[[f32; 4]; 2],
    eye_px: [usize; 2],
    foveation: Option<FoveationParams>,
    (quant, ratio): (u8, f32),
    direct: bool,
) {
    let eyes = tan.map(|t| EyeIntrinsics {
        tan_left: t[0],
        tan_right: t[1],
        tan_up: t[2],
        tan_down: t[3],
        width: eye_px[0],
        height: eye_px[1],
    });
    let to_linear = |eye: usize, uv: [f32; 2]| foveation.map_or(uv, |f| f.unwarp(eye == 1, uv));
    let to_encoded = |eye: usize, uv: [f32; 2]| foveation.map_or(uv, |f| f.warp(eye == 1, uv));
    let lens = foveation.is_some().then_some(EyeLens {
        to_linear: &to_linear,
        to_encoded: &to_encoded,
    });
    let field = hands.field;
    let levels = field.moves().map(|hand| {
        let inverse = hand.map_or(0.0, |hand| hand.inverse);
        let top = f32::from(WIRE_DEPTH_TOP);
        (inverse / WIRE_MAX_INVERSE * top).round().clamp(0.0, top) as u8
    });
    // A few anchors alone in a hand go with it.
    let anchors: Vec<bool> = words.iter().map(|word| word & ANCHOR != 0).collect();
    for (word, carried) in words.iter_mut().zip(field.carried_anchors(&anchors)) {
        if carried {
            *word &= !ANCHOR;
        }
    }
    // The depth of the field is what is behind them. Never stamp hand depth or
    // hand motion onto sharp static anchors (`anchor == true`: menus, text,
    // static walls) so a hand moving in front of UI never twists static menus.
    for (word, owner) in words.iter_mut().zip(field.owner()) {
        if *word & ANCHOR != 0 {
            continue;
        }
        if let Some(level) = usize::from(*owner).checked_sub(1).map(|h| levels[h]) {
            *word = *word & !depth_word(WIRE_DEPTH_TOP, true) | depth_word(level, false);
        }
    }
    let put = |block: usize, vector: [f32; 2]| {
        let vector = vector.map(|v| {
            (v * f32::from(quant))
                .round()
                .clamp(-WORD_REACH, WORD_REACH) as i32
        });
        if let Some(word) = words.get_mut(block) {
            if *word & ANCHOR != 0 {
                return;
            }
            let depth = *word & depth_word(WIRE_DEPTH_TOP, true);
            *word = field_word(vector, 3, false) | depth | HAND;
        }
    };
    if direct {
        field.steer_direct(&eyes, hands.head, &hands.grips, 0.0, lens, put);
    } else {
        field.steer(&eyes, hands.head, &hands.grips, ratio, lens, put);
    }
}

/// Longest believable step of an eye between two refreshes, metres. Beyond it
/// the tracking jumped and there is no parallax to follow until another frame.
const MAX_EYE_STEP: f32 = 0.15;

/// How far from its frame the world follows the head exactly, metres. Past it
/// the frame has too little behind its edges to stretch, and [`held`] slows
/// down until twice as far.
const EYE_REACH: f32 = 0.1;

/// Where the eyes were when the frame on screen appeared.
///
/// Real frames are shown as they are, with whatever error the predicted pose
/// had when they were rendered. Measuring from their first refresh, and not from
/// that pose, keeps the same error in the synthesized ones: otherwise the world
/// would tremble between the two.
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) struct ShownEyes {
    frame: Option<ShownAt>,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct ShownAt {
    revision: u64,
    first: [[f32; 3]; 2],
    last: [[f32; 3]; 2],
    jumped: bool,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn between(from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| to[i] - from[i])
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn length(v: [f32; 3]) -> f32 {
    v.iter().map(|c| c * c).sum::<f32>().sqrt()
}

/// `step` as it is up to [`EYE_REACH`], then ever shorter: it never jumps and
/// never gets to twice that.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn held(step: [f32; 3]) -> [f32; 3] {
    let far = length(step) / EYE_REACH;
    if far <= 1.0 {
        return step;
    }
    let scale = (2.0 - (1.0 - far).exp()) / far;
    step.map(|c| c * scale)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl ShownEyes {
    /// Notes the eyes at a refresh that shows frame `revision`, and returns how
    /// far each one moved since its first refresh, in the axes of `orientation`
    /// (each eye of the frame).
    pub(crate) fn moved(
        &mut self,
        revision: u64,
        eyes: [[f32; 3]; 2],
        orientation: [Quat; 2],
    ) -> [[f32; 3]; 2] {
        let Some(shown) = self.frame.as_mut().filter(|s| s.revision == revision) else {
            self.frame = Some(ShownAt {
                revision,
                first: eyes,
                last: eyes,
                jumped: false,
            });
            return [[0.0; 3]; 2];
        };
        let near = |eye: usize| length(between(shown.last[eye], eyes[eye])) <= MAX_EYE_STEP;
        shown.jumped |= !(near(0) && near(1));
        shown.last = eyes;
        if shown.jumped {
            return [[0.0; 3]; 2];
        }
        let first = shown.first;
        [0, 1].map(|eye| {
            let step = held(between(first[eye], eyes[eye]));
            orientation[eye].conjugate().rotate(step)
        })
    }
}

/// `[center_x, center_y, ratio_x, ratio_y]` of one eye.
pub(crate) fn eye_fov(foveation: Option<FoveationParams>, eye: usize) -> [f32; 4] {
    foveation.map_or(LINEAR_FOV, |f| {
        let [cx, cy] = f.center(eye == 1);
        [cx, cy, f.edge_ratio[0], f.edge_ratio[1]]
    })
}

/// Converts a unit quaternion to a Rodrigues axis-angle vector `[ax, ay, az, angle]`.
fn quat_to_rodrigues(q: Quat) -> [f32; 4] {
    let Some(Quat([mut x, mut y, mut z, mut w])) = q.normalized() else {
        return [0.0; 4];
    };
    if w < 0.0 {
        x = -x;
        y = -y;
        z = -z;
        w = -w;
    }
    let sin_half = (x * x + y * y + z * z).sqrt();
    if sin_half < 1e-6 {
        return [0.0; 4];
    }
    let angle = 2.0 * sin_half.atan2(w);
    let scale = angle / sin_half;
    [x * scale, y * scale, z * scale, angle]
}

/// Metadata of one quarter-resolution temporal history frame.
#[derive(Clone, Debug)]
struct HistoryMeta {
    frame_revision: u64,
    shape: FieldShape,
    /// Packed `level (7 bits) | (attached << 7)` per block for both eyes.
    depth_bytes: Vec<u8>,
    eye_pos: [[f32; 3]; 2],
    eye_quat: [Quat; 2],
}

/// One ping-pong quarter-resolution side-by-side history texture.
struct HistorySlot {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    layout: vk::ImageLayout,
    meta: Option<HistoryMeta>,
}

impl Default for HistorySlot {
    fn default() -> Self {
        Self {
            image: vk::Image::null(),
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            layout: vk::ImageLayout::UNDEFINED,
            meta: None,
        }
    }
}

/// One swapchain image: its two eye layers and the per-image field buffer.
struct Slot {
    color_views: [vk::ImageView; 2],
    framebuffers: [vk::Framebuffer; 2],
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: *mut u32,
    mapped_extra: *mut WarpExtraGpu,
    descriptor_set: vk::DescriptorSet,
    /// Allocation ID of the source image view currently bound in `descriptor_set`.
    source_id: Option<u64>,
    /// Index (`0` or `1`) of the history image currently bound at binding 2.
    history_bound: Option<usize>,
    /// Timestamps were written by the last recording of this slot.
    timing_pending: bool,
}

/// The mesh-warp pipeline for one swapchain (format, size, images).
pub(crate) struct SswWarpProgram {
    device: ash::Device,
    render_pass: vk::RenderPass,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    /// Watertight warp pipeline (`ENABLE_INPAINT = false`): fast Adreno register
    /// footprint with zero hole-inpainting overhead.
    pipeline: vk::Pipeline,
    /// V3 depth-cut + 3-tier disocclusion inpainting pipeline (`ENABLE_INPAINT = true`).
    inpaint_pipeline: vk::Pipeline,
    /// Same render pass and fragment shader, one full-eye quad, no depth test.
    present_pipeline: vk::Pipeline,
    shaders: [vk::ShaderModule; 3],
    sampler: vk::Sampler,
    descriptor_pool: vk::DescriptorPool,
    depth_image: vk::Image,
    depth_memory: vk::DeviceMemory,
    depth_view: vk::ImageView,
    /// Ping-pong quarter-resolution side-by-side temporal history cache (V3 Tier 2).
    history: [HistorySlot; 2],
    history_extent: vk::Extent2D,
    history_write_idx: usize,
    extent: vk::Extent2D,
    slots: Vec<Slot>,
    query_pool: vk::QueryPool,
    /// `(ns per timestamp tick, valid bit width)` when the queue supports timestamps.
    timestamp_timing: Option<(f32, u32)>,
    /// Dither the final 8-bit write (C3). Only the tests turn it off.
    dither: bool,
}

// SAFETY: the mapped pointers belong to memory owned by this program and are
// only touched through `&mut self`; Vulkan handles are plain integers.
unsafe impl Send for SswWarpProgram {}

impl fmt::Debug for SswWarpProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SswWarpProgram")
            .field("extent", &(self.extent.width, self.extent.height))
            .field("slots", &self.slots.len())
            .finish_non_exhaustive()
    }
}

fn memory_type(
    memory: &vk::PhysicalDeviceMemoryProperties,
    bits: u32,
    wanted: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..memory.memory_type_count).find(|&index| {
        bits & (1 << index) != 0
            && memory.memory_types[index as usize]
                .property_flags
                .contains(wanted)
    })
}

impl SswWarpProgram {
    /// Builds the pipeline for `images` (each with two layers, one per eye)
    /// of `format` and `extent`. `timestamp_timing` (`(period_ns, valid_bits)`)
    /// enables GPU timing.
    ///
    /// # Safety
    /// `device` is live and `images` are its images with
    /// `COLOR_ATTACHMENT` usage; they outlive the program.
    pub(crate) unsafe fn new(
        device: &ash::Device,
        memory: &vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        extent: vk::Extent2D,
        images: &[vk::Image],
        filter: vk::Filter,
        timestamp_timing: Option<(f32, u32)>,
    ) -> Result<Self, WarpError> {
        let mut program = Self {
            device: device.clone(),
            render_pass: vk::RenderPass::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            inpaint_pipeline: vk::Pipeline::null(),
            present_pipeline: vk::Pipeline::null(),
            shaders: [vk::ShaderModule::null(); 3],
            sampler: vk::Sampler::null(),
            descriptor_pool: vk::DescriptorPool::null(),
            depth_image: vk::Image::null(),
            depth_memory: vk::DeviceMemory::null(),
            depth_view: vk::ImageView::null(),
            history: [HistorySlot::default(), HistorySlot::default()],
            history_extent: vk::Extent2D {
                width: (extent.width / 2).max(64),
                height: (extent.height / 4).max(64),
            },
            history_write_idx: 0,
            extent,
            slots: Vec::with_capacity(images.len()),
            query_pool: vk::QueryPool::null(),
            timestamp_timing: timestamp_timing.filter(|&(_, bits)| bits > 0),
            dither: true,
        };
        // SAFETY: every object is created on `device`; on error `program`
        // drops and destroys whatever was created so far.
        unsafe {
            program.create_pipeline(format, filter)?;
            program.create_depth(memory)?;
            program.create_history(memory, format)?;
            program.create_slots(memory, format, images)?;
        }
        Ok(program)
    }

    unsafe fn create_pipeline(
        &mut self,
        format: vk::Format,
        filter: vk::Filter,
    ) -> Result<(), WarpError> {
        let device = &self.device;
        // SAFETY: plain object creation on a live device (see `new`).
        unsafe {
            let attachments = [
                vk::AttachmentDescription::default()
                    .format(format)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
                vk::AttachmentDescription::default()
                    .format(DEPTH_FORMAT)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(vk::AttachmentLoadOp::CLEAR)
                    .store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .initial_layout(vk::ImageLayout::UNDEFINED)
                    .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            ];
            let color = [vk::AttachmentReference {
                attachment: 0,
                layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            }];
            let depth = vk::AttachmentReference {
                attachment: 1,
                layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
            };
            let subpass = [vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(&color)
                .depth_stencil_attachment(&depth)];
            // The depth image is shared by both eyes and every frame: order
            // its clears after the previous pass's tests.
            let dependency = [vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                )
                .src_access_mask(vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE)
                .dst_stage_mask(
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                        | vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                        | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                )
                .dst_access_mask(
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                        | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                        | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                )];
            self.render_pass = device
                .create_render_pass(
                    &vk::RenderPassCreateInfo::default()
                        .attachments(&attachments)
                        .subpasses(&subpass)
                        .dependencies(&dependency),
                    None,
                )
                .map_err(|e| WarpError::new("create render pass", e))?;

            let bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(3)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT),
            ];
            self.set_layout = device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .map_err(|e| WarpError::new("create descriptor set layout", e))?;
            let set_layouts = [self.set_layout];
            let push = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
                .size(PUSH_BYTES as u32)];
            self.pipeline_layout = device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&set_layouts)
                        .push_constant_ranges(&push),
                    None,
                )
                .map_err(|e| WarpError::new("create pipeline layout", e))?;

            for (slot, spv) in [VERTEX_SPV, FRAGMENT_SPV, PRESENT_VERTEX_SPV]
                .into_iter()
                .enumerate()
            {
                let words = ash::util::read_spv(&mut Cursor::new(spv))
                    .map_err(|e| WarpError::new("read SPIR-V", e))?;
                self.shaders[slot] = device
                    .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                    .map_err(|e| WarpError::new("create shader module", e))?;
            }
            // SRGB_TARGET (constant_id 0): the view encodes on write, so
            // the shader dithers in the encoded domain.
            // ENABLE_INPAINT (constant_id 1): false on the watertight warp and
            // present pipelines so the driver dead-code-eliminates inpaint_hole.
            let srgb_target = u32::from(is_srgb(format));
            let spec_entries = [
                vk::SpecializationMapEntry {
                    constant_id: 0,
                    offset: 0,
                    size: 4,
                },
                vk::SpecializationMapEntry {
                    constant_id: 1,
                    offset: 4,
                    size: 4,
                },
            ];
            let mut spec_data_watertight = [0u8; 8];
            spec_data_watertight[0..4].copy_from_slice(&srgb_target.to_le_bytes());
            spec_data_watertight[4..8].copy_from_slice(&0u32.to_le_bytes());
            let spec_watertight = vk::SpecializationInfo::default()
                .map_entries(&spec_entries)
                .data(&spec_data_watertight);
            let mut spec_data_inpaint = [0u8; 8];
            spec_data_inpaint[0..4].copy_from_slice(&srgb_target.to_le_bytes());
            spec_data_inpaint[4..8].copy_from_slice(&1u32.to_le_bytes());
            let spec_inpaint = vk::SpecializationInfo::default()
                .map_entries(&spec_entries)
                .data(&spec_data_inpaint);
            let fragment_stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(self.shaders[1])
                .name(c"main")
                .specialization_info(&spec_watertight);
            let inpaint_fragment_stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(self.shaders[1])
                .name(c"main")
                .specialization_info(&spec_inpaint);
            let vertex_stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(self.shaders[0])
                .name(c"main");
            let stages = [vertex_stage, fragment_stage];
            let inpaint_stages = [vertex_stage, inpaint_fragment_stage];
            let present_stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(self.shaders[2])
                    .name(c"main"),
                fragment_stage,
            ];
            let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let viewport = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            // Folds flip triangles: never cull.
            let raster = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
                .line_width(1.0);
            let multisample = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let depth_state = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(true)
                .depth_write_enable(true)
                .depth_compare_op(vk::CompareOp::LESS);
            let no_depth = vk::PipelineDepthStencilStateCreateInfo::default();
            let blend_attachment = [vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blend =
                vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachment);
            let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic =
                vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
            let info = [
                vk::GraphicsPipelineCreateInfo::default()
                    .stages(&stages)
                    .vertex_input_state(&vertex_input)
                    .input_assembly_state(&assembly)
                    .viewport_state(&viewport)
                    .rasterization_state(&raster)
                    .multisample_state(&multisample)
                    .depth_stencil_state(&depth_state)
                    .color_blend_state(&blend)
                    .dynamic_state(&dynamic)
                    .layout(self.pipeline_layout)
                    .render_pass(self.render_pass)
                    .subpass(0),
                vk::GraphicsPipelineCreateInfo::default()
                    .stages(&present_stages)
                    .vertex_input_state(&vertex_input)
                    .input_assembly_state(&assembly)
                    .viewport_state(&viewport)
                    .rasterization_state(&raster)
                    .multisample_state(&multisample)
                    .depth_stencil_state(&no_depth)
                    .color_blend_state(&blend)
                    .dynamic_state(&dynamic)
                    .layout(self.pipeline_layout)
                    .render_pass(self.render_pass)
                    .subpass(0),
                vk::GraphicsPipelineCreateInfo::default()
                    .stages(&inpaint_stages)
                    .vertex_input_state(&vertex_input)
                    .input_assembly_state(&assembly)
                    .viewport_state(&viewport)
                    .rasterization_state(&raster)
                    .multisample_state(&multisample)
                    .depth_stencil_state(&depth_state)
                    .color_blend_state(&blend)
                    .dynamic_state(&dynamic)
                    .layout(self.pipeline_layout)
                    .render_pass(self.render_pass)
                    .subpass(0),
            ];
            let pipelines = device
                .create_graphics_pipelines(vk::PipelineCache::null(), &info, None)
                .map_err(|(_, e)| WarpError::new("create graphics pipelines", e))?;
            self.pipeline = pipelines[0];
            self.present_pipeline = pipelines[1];
            self.inpaint_pipeline = pipelines[2];

            self.sampler = device
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(filter)
                        .min_filter(filter)
                        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .max_lod(0.0),
                    None,
                )
                .map_err(|e| WarpError::new("create sampler", e))?;
        }
        Ok(())
    }

    unsafe fn create_depth(
        &mut self,
        memory: &vk::PhysicalDeviceMemoryProperties,
    ) -> Result<(), WarpError> {
        let device = &self.device;
        // SAFETY: plain object creation on a live device (see `new`).
        unsafe {
            self.depth_image = device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(DEPTH_FORMAT)
                        .extent(vk::Extent3D {
                            width: self.extent.width,
                            height: self.extent.height,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )
                .map_err(|e| WarpError::new("create depth image", e))?;
            let requirements = device.get_image_memory_requirements(self.depth_image);
            let index = memory_type(
                memory,
                requirements.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .or_else(|| {
                memory_type(
                    memory,
                    requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::empty(),
                )
            })
            .ok_or_else(|| WarpError::new("select depth memory", "no compatible type"))?;
            self.depth_memory = device
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(requirements.size)
                        .memory_type_index(index),
                    None,
                )
                .map_err(|e| WarpError::new("allocate depth memory", e))?;
            device
                .bind_image_memory(self.depth_image, self.depth_memory, 0)
                .map_err(|e| WarpError::new("bind depth memory", e))?;
            self.depth_view = device
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(self.depth_image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(DEPTH_FORMAT)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::DEPTH,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    None,
                )
                .map_err(|e| WarpError::new("create depth view", e))?;
        }
        Ok(())
    }

    unsafe fn create_history(
        &mut self,
        memory: &vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
    ) -> Result<(), WarpError> {
        let device = &self.device;
        let extent = self.history_extent;
        // SAFETY: plain object creation on a live device; Drop destroys created handles.
        unsafe {
            for slot in &mut self.history {
                slot.image = device
                    .create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(format)
                            .extent(vk::Extent3D {
                                width: extent.width,
                                height: extent.height,
                                depth: 1,
                            })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .tiling(vk::ImageTiling::OPTIMAL)
                            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
                            .sharing_mode(vk::SharingMode::EXCLUSIVE)
                            .initial_layout(vk::ImageLayout::UNDEFINED),
                        None,
                    )
                    .map_err(|e| WarpError::new("create history image", e))?;
                let req = device.get_image_memory_requirements(slot.image);
                let index = memory_type(
                    memory,
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                )
                .or_else(|| {
                    memory_type(
                        memory,
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::empty(),
                    )
                })
                .ok_or_else(|| WarpError::new("select history memory", "no compatible type"))?;
                slot.memory = device
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(index),
                        None,
                    )
                    .map_err(|e| WarpError::new("allocate history memory", e))?;
                device
                    .bind_image_memory(slot.image, slot.memory, 0)
                    .map_err(|e| WarpError::new("bind history memory", e))?;
                slot.view = device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(slot.image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format)
                            .subresource_range(COLOR_LAYER_RANGE(0)),
                        None,
                    )
                    .map_err(|e| WarpError::new("create history view", e))?;
            }
        }
        Ok(())
    }

    unsafe fn create_slots(
        &mut self,
        memory: &vk::PhysicalDeviceMemoryProperties,
        format: vk::Format,
        images: &[vk::Image],
    ) -> Result<(), WarpError> {
        let count = images.len() as u32;
        let device = self.device.clone();
        // SAFETY: plain object creation on a live device (see `new`); each
        // slot is pushed as soon as its first handle exists so Drop sees it.
        unsafe {
            let sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(count * 2),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(count),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(count),
            ];
            self.descriptor_pool = device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(count)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(|e| WarpError::new("create descriptor pool", e))?;
            if self.timestamp_timing.is_some() {
                self.query_pool = device
                    .create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(count * 2),
                        None,
                    )
                    .map_err(|e| WarpError::new("create timestamp pool", e))?;
            }
            for &image in images {
                self.slots.push(Slot {
                    color_views: [vk::ImageView::null(); 2],
                    framebuffers: [vk::Framebuffer::null(); 2],
                    buffer: vk::Buffer::null(),
                    memory: vk::DeviceMemory::null(),
                    mapped: std::ptr::null_mut(),
                    mapped_extra: std::ptr::null_mut(),
                    descriptor_set: vk::DescriptorSet::null(),
                    source_id: None,
                    history_bound: None,
                    timing_pending: false,
                });
                let slot = self.slots.last_mut().expect("pushed above");
                for layer in 0..2 {
                    slot.color_views[layer] = device
                        .create_image_view(
                            &vk::ImageViewCreateInfo::default()
                                .image(image)
                                .view_type(vk::ImageViewType::TYPE_2D)
                                .format(format)
                                .subresource_range(COLOR_LAYER_RANGE(layer as u32)),
                            None,
                        )
                        .map_err(|e| WarpError::new("create eye view", e))?;
                    let attachments = [slot.color_views[layer], self.depth_view];
                    slot.framebuffers[layer] = device
                        .create_framebuffer(
                            &vk::FramebufferCreateInfo::default()
                                .render_pass(self.render_pass)
                                .attachments(&attachments)
                                .width(self.extent.width)
                                .height(self.extent.height)
                                .layers(1),
                            None,
                        )
                        .map_err(|e| WarpError::new("create eye framebuffer", e))?;
                }
                slot.buffer = device
                    .create_buffer(
                        &vk::BufferCreateInfo::default()
                            .size(SLOT_BUFFER_BYTES)
                            .usage(
                                vk::BufferUsageFlags::STORAGE_BUFFER
                                    | vk::BufferUsageFlags::UNIFORM_BUFFER,
                            )
                            .sharing_mode(vk::SharingMode::EXCLUSIVE),
                        None,
                    )
                    .map_err(|e| WarpError::new("create field buffer", e))?;
                let requirements = device.get_buffer_memory_requirements(slot.buffer);
                let index = memory_type(
                    memory,
                    requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
                .ok_or_else(|| WarpError::new("select field memory", "no host-coherent type"))?;
                slot.memory = device
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(requirements.size)
                            .memory_type_index(index),
                        None,
                    )
                    .map_err(|e| WarpError::new("allocate field memory", e))?;
                device
                    .bind_buffer_memory(slot.buffer, slot.memory, 0)
                    .map_err(|e| WarpError::new("bind field memory", e))?;
                let raw_mapped = device
                    .map_memory(
                        slot.memory,
                        0,
                        SLOT_BUFFER_BYTES,
                        vk::MemoryMapFlags::empty(),
                    )
                    .map_err(|e| WarpError::new("map field memory", e))?;
                slot.mapped = raw_mapped.cast();
                slot.mapped_extra = raw_mapped.cast::<u8>().add(EXTRA_OFFSET as usize).cast();
                *slot.mapped_extra = WarpExtraGpu::default();
                let layouts = [self.set_layout];
                slot.descriptor_set = device
                    .allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(self.descriptor_pool)
                            .set_layouts(&layouts),
                    )
                    .map_err(|e| WarpError::new("allocate descriptor set", e))?[0];
                let buffer_info = [vk::DescriptorBufferInfo::default()
                    .buffer(slot.buffer)
                    .offset(0)
                    .range(FIELD_BYTES)];
                let extra_info = [vk::DescriptorBufferInfo::default()
                    .buffer(slot.buffer)
                    .offset(EXTRA_OFFSET)
                    .range(EXTRA_BYTES)];
                let hist_info = [vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(self.history[0].view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                device.update_descriptor_sets(
                    &[
                        vk::WriteDescriptorSet::default()
                            .dst_set(slot.descriptor_set)
                            .dst_binding(1)
                            .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                            .buffer_info(&buffer_info),
                        vk::WriteDescriptorSet::default()
                            .dst_set(slot.descriptor_set)
                            .dst_binding(2)
                            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                            .image_info(&hist_info),
                        vk::WriteDescriptorSet::default()
                            .dst_set(slot.descriptor_set)
                            .dst_binding(3)
                            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                            .buffer_info(&extra_info),
                    ],
                    &[],
                );
                slot.history_bound = Some(0);
            }
        }
        Ok(())
    }

    /// Records the warp of `source` by `ratio` source intervals into the
    /// swapchain image of `slot`, leaving it in `COLOR_ATTACHMENT_OPTIMAL`.
    /// Returns the GPU time of the previous recording of this slot, in µs.
    ///
    /// # Safety
    /// `command` is recording on the device's graphics queue; the previous
    /// submission that used `slot` has completed; `source.image` stays alive
    /// and in `TRANSFER_SRC_OPTIMAL` until this submission completes, and has
    /// `SAMPLED` usage.
    pub(crate) unsafe fn record(
        &mut self,
        command: vk::CommandBuffer,
        slot_index: usize,
        source: WarpSource,
        field: &MotionField,
        ratio: f32,
        head: Option<HeadShift<'_>>,
    ) -> Result<Option<u32>, WarpError> {
        let shape = field.shape();
        if shape.eyes() != 2 || shape.blocks() > MAX_FIELD_WORDS {
            return Err(WarpError::new(
                "check field",
                "needs two eyes within limits",
            ));
        }
        if head.is_some_and(|head| head.depth.shape() != shape) {
            return Err(WarpError::new("check depth", "not the grid of the field"));
        }
        let extent = self.extent;
        let history_extent = self.history_extent;
        let query_pool = self.query_pool;
        let timestamp_timing = self.timestamp_timing;
        let device = self.device.clone();
        let sampler = self.sampler;
        let width = source.extent.width as f32;
        let height = source.extent.height as f32;
        let quads = u32::from(shape.grid_w()) * u32::from(shape.grid_h());

        // Select the ping-pong history image holding the *previous* frame (not
        // `source.frame_revision`, which changes on every new decoded frame even
        // when `source.source_id` is recycled from the converted-image pool).
        let write_already_has_source = self.history[self.history_write_idx]
            .meta
            .as_ref()
            .is_some_and(|m| m.frame_revision == source.frame_revision);
        let read_idx = if write_already_has_source {
            1 - self.history_write_idx
        } else {
            self.history_write_idx
        };
        let read_hist_view = self.history[read_idx].view;
        let read_hist_image = self.history[read_idx].image;
        let read_hist_needs_init = self.history[read_idx].layout == vk::ImageLayout::UNDEFINED;

        // Check if temporal history matches this frame's grid and has enough
        // angular overlap (exact ray rotation q_hist^-1 * q_cur is applied in
        // the fragment shader).
        let v3_opt = head.and_then(|h| h.v3);
        let hist_valid = match (head, v3_opt, self.history[read_idx].meta.as_ref()) {
            (Some(_), Some(v3), Some(meta))
                if meta.frame_revision != source.frame_revision
                    && meta.shape == shape
                    && v3.depth_cut_threshold > 0.0 =>
            {
                v3.source_eyes.is_some_and(|(_, cur_q)| {
                    let dot = |a: Quat, b: Quat| {
                        (a.0[0] * b.0[0] + a.0[1] * b.0[1] + a.0[2] * b.0[2] + a.0[3] * b.0[3])
                            .abs()
                    };
                    // Require strong view overlap (~<= 16° between consecutive frames).
                    dot(meta.eye_quat[0], cur_q[0]) >= 0.99
                        && dot(meta.eye_quat[1], cur_q[1]) >= 0.99
                })
            }
            _ => false,
        };

        let slot = self
            .slots
            .get_mut(slot_index)
            .ok_or_else(|| WarpError::new("select slot", "index out of range"))?;
        // SAFETY: see the function contract; the slot's buffer, views and
        // descriptor set are no longer read by the GPU.
        unsafe {
            let previous_us = take_timing(&device, query_pool, timestamp_timing, slot_index, slot);

            // Field: one word per block ([`field_word`], [`depth_word`]).
            // On a Reflex-2 real-frame warp (`ratio <= 0` with `direct_hands`),
            // non-hand scene vectors are zeroed so only measured controller
            // displacement moves hand blocks (effective shader ratio = 1.0).
            let direct_hands = ratio <= 0.0
                && v3_opt.is_some_and(|v| v.direct_hands)
                && head
                    .and_then(|h| h.hands)
                    .is_some_and(|h| h.field.shape() == shape);
            let shader_ratio = if direct_hands { 1.0 } else { ratio };
            let anchors = anchor_mask(field);
            let words = std::slice::from_raw_parts_mut(slot.mapped, TOTAL_SSBO_WORDS);
            for (((word, vector), confidence), anchor) in words[..shape.blocks()]
                .iter_mut()
                .zip(field.vectors())
                .zip(field.confidence())
                .zip(anchors)
            {
                let v = if direct_hands {
                    [0, 0]
                } else {
                    vector.map(i32::from)
                };
                *word = field_word(v, *confidence, anchor);
            }
            if let Some(head) = head {
                for (word, (level, attached)) in
                    words[..shape.blocks()].iter_mut().zip(head.depth.blocks())
                {
                    *word |= depth_word(level, attached);
                }
                if let Some(hands) = head.hands.filter(|h| h.field.shape() == shape) {
                    let (x0, x1) = source.eye_x[0];
                    let eye_px = [(x1 - x0).max(1) as usize, source.extent.height as usize];
                    let step = (shape.quant(), shader_ratio);
                    steer_words(
                        &mut words[..shape.blocks()],
                        &hands,
                        &head.tan,
                        eye_px,
                        source.foveation,
                        step,
                        direct_hands,
                    );
                }
            }

            // Pack previous-frame depth bytes right after the current field for Tier 2.
            let prev_depth_word_offset = (shape.blocks().div_ceil(4) * 4).min(MAX_FIELD_WORDS);
            if hist_valid {
                if let Some(meta) = self.history[read_idx].meta.as_ref() {
                    let dst_words = &mut words[prev_depth_word_offset..];
                    for (wi, chunk) in meta.depth_bytes.chunks(4).enumerate() {
                        if wi >= dst_words.len() {
                            break;
                        }
                        let mut packed = 0u32;
                        for (bi, &b) in chunk.iter().enumerate() {
                            packed |= u32::from(b) << (bi * 8);
                        }
                        dst_words[wi] = packed;
                    }
                }
            }

            // Populate WarpExtra UBO for both eyes.
            let mut extra = WarpExtraGpu::default();
            if let (Some(head), Some(v3)) = (head, v3_opt) {
                let rects = [0, 1].map(|e| {
                    let (x0, x1) = source.eye_x[e];
                    let eye_w = (x1 - x0).max(1) as f32;
                    [x0 as f32 / width, 0.0, eye_w / width, 1.0]
                });
                let fovs = [0, 1].map(|e| eye_fov(source.foveation, e));
                let hist_meta = hist_valid
                    .then(|| self.history[read_idx].meta.as_ref())
                    .flatten();
                for eye in 0..2 {
                    let other = 1 - eye;
                    let ipd_sign = if eye == 0 { 1.0 } else { -1.0 };
                    let other_shift = [
                        ipd_sign * v3.ipd_m - head.moved[eye][0],
                        -head.moved[eye][1],
                        -head.moved[eye][2],
                        v3.depth_cut_threshold.max(0.0),
                    ];
                    let (hist_src_rect, hist_shift, hist_rot) = match (hist_meta, v3.source_eyes) {
                        (Some(meta), Some((cur_pos, cur_quat))) => {
                            let step_world = between(cur_pos[eye], meta.eye_pos[eye]);
                            let hist_to_cur = cur_quat[eye].conjugate().rotate(step_world);
                            let shift = [
                                hist_to_cur[0] - head.moved[eye][0],
                                hist_to_cur[1] - head.moved[eye][1],
                                hist_to_cur[2] - head.moved[eye][2],
                                v3.depth_gate_tolerance.max(0.01),
                            ];
                            let hrot =
                                quat_to_rodrigues(meta.eye_quat[eye].conjugate() * cur_quat[eye]);
                            let hrect = if eye == 0 {
                                [0.0, 0.0, 0.5, 1.0]
                            } else {
                                [0.5, 0.0, 0.5, 1.0]
                            };
                            (hrect, shift, hrot)
                        }
                        _ => (
                            [0.0; 4],
                            [0.0, 0.0, 0.0, v3.depth_gate_tolerance.max(0.01)],
                            [0.0; 4],
                        ),
                    };
                    let r = v3.stick_rotation[eye];
                    let r_len = (r[0] * r[0] + r[1] * r[1] + r[2] * r[2]).sqrt();
                    extra.eye[eye] = EyeExtraGpu {
                        other_src_rect: rects[other],
                        other_fov: fovs[other],
                        other_tan_lrud: head.tan[other],
                        other_shift,
                        hist_src_rect,
                        hist_shift,
                        hist_rot,
                        stick_rot: [
                            r[0],
                            r[1],
                            r[2],
                            if r_len.is_finite() { r_len } else { 0.0 },
                        ],
                        meta: [
                            other as u32 * quads,
                            prev_depth_word_offset as u32,
                            eye as u32 * quads,
                            0,
                        ],
                    };
                }
            }
            *slot.mapped_extra = extra;

            if slot.source_id != Some(source.source_id) {
                let image_info = [vk::DescriptorImageInfo::default()
                    .sampler(sampler)
                    .image_view(source.image_view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                device.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(slot.descriptor_set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&image_info)],
                    &[],
                );
                slot.source_id = Some(source.source_id);
            }
            if slot.history_bound != Some(read_idx) {
                let hist_info = [vk::DescriptorImageInfo::default()
                    .sampler(sampler)
                    .image_view(read_hist_view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                device.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(slot.descriptor_set)
                        .dst_binding(2)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&hist_info)],
                    &[],
                );
                slot.history_bound = Some(read_idx);
            }

            if read_hist_needs_init {
                image_barrier(
                    &device,
                    command,
                    read_hist_image,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
                self.history[read_idx].layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            }

            source_barrier(
                &device,
                command,
                source.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
            if timestamp_timing.is_some() {
                device.cmd_reset_query_pool(command, query_pool, slot_index as u32 * 2, 2);
                device.cmd_write_timestamp(
                    command,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    query_pool,
                    slot_index as u32 * 2,
                );
            }

            let clear = [
                vk::ClearValue::default(),
                vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: 1.0,
                        stencil: 0,
                    },
                },
            ];
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            };
            let v3_flags = match v3_opt {
                Some(v3) if head.is_some() && v3.depth_cut_threshold > 0.0 => {
                    FLAG_INPAINT | if hist_valid { FLAG_HIST_VALID } else { 0 }
                }
                _ => 0,
            };
            for eye in 0..2 {
                let (x0, x1) = source.eye_x[eye];
                let eye_w = (x1 - x0).max(1) as f32;
                // Real frames shown 1:1 are exact copies, so a softer
                // synthesized one in between flickers. Scaled or foveated
                // real frames are bilinear too: there both must match.
                let one_to_one = (x1 - x0, source.extent.height)
                    == (extent.width as i32, extent.height)
                    && eye_fov(source.foveation, eye)[2..] == LINEAR_FOV[2..];
                let sharp = if one_to_one { FLAG_SHARP } else { 0 };
                let push = push_constants(
                    [x0 as f32 / width, 0.0, eye_w / width, 1.0],
                    [eye_w, height],
                    shader_ratio,
                    1.0 / f32::from(shape.quant()),
                    [
                        u32::from(shape.grid_w()),
                        u32::from(shape.grid_h()),
                        u32::from(shape.block_px()),
                        eye as u32 * quads,
                    ],
                    sharp | v3_flags | if self.dither { FLAG_DITHER } else { 0 },
                    head_push(eye_fov(source.foveation, eye), head, eye),
                );
                device.cmd_begin_render_pass(
                    command,
                    &vk::RenderPassBeginInfo::default()
                        .render_pass(self.render_pass)
                        .framebuffer(slot.framebuffers[eye])
                        .render_area(area)
                        .clear_values(&clear),
                    vk::SubpassContents::INLINE,
                );
                let active_pipeline = if (v3_flags & FLAG_INPAINT) != 0 {
                    self.inpaint_pipeline
                } else {
                    self.pipeline
                };
                device.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, active_pipeline);
                device.cmd_bind_descriptor_sets(
                    command,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.pipeline_layout,
                    0,
                    &[slot.descriptor_set],
                    &[],
                );
                device.cmd_set_viewport(
                    command,
                    0,
                    &[vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: extent.width as f32,
                        height: extent.height as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    }],
                );
                device.cmd_set_scissor(command, 0, &[area]);
                device.cmd_push_constants(
                    command,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    &push,
                );
                // The mesh, then one full-eye quad behind it.
                device.cmd_draw(command, quads * 6 + 6, 1, 0, 0);
                device.cmd_end_render_pass(command);
            }

            if timestamp_timing.is_some() {
                device.cmd_write_timestamp(
                    command,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    query_pool,
                    slot_index as u32 * 2 + 1,
                );
                slot.timing_pending = true;
            }
            source_barrier(
                &device,
                command,
                source.image,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            );

            // Capture this real frame once into the ping-pong ¼-res history cache
            // so the *next* real frame has it ready for Tier 2 vertical inpainting.
            if let (Some(head), Some(v3)) = (head, v3_opt) {
                if let Some((eye_pos, eye_quat)) = v3.source_eyes {
                    if v3.depth_cut_threshold > 0.0 && !write_already_has_source {
                        if self.history[self.history_write_idx].meta.is_some() {
                            self.history_write_idx = 1 - self.history_write_idx;
                        }
                        let dst = &mut self.history[self.history_write_idx];
                        image_barrier(
                            &device,
                            command,
                            dst.image,
                            dst.layout,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        );
                        let subresource = vk::ImageSubresourceLayers {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            base_array_layer: 0,
                            layer_count: 1,
                        };
                        let half_w = (history_extent.width / 2) as i32;
                        let dst_h = history_extent.height as i32;
                        let regions = [0usize, 1].map(|eye| {
                            let (sx0, sx1) = source.eye_x[eye];
                            let dx0 = if eye == 0 { 0 } else { half_w };
                            let dx1 = if eye == 0 {
                                half_w
                            } else {
                                history_extent.width as i32
                            };
                            vk::ImageBlit {
                                src_subresource: subresource,
                                src_offsets: [
                                    vk::Offset3D { x: sx0, y: 0, z: 0 },
                                    vk::Offset3D {
                                        x: sx1,
                                        y: source.extent.height as i32,
                                        z: 1,
                                    },
                                ],
                                dst_subresource: subresource,
                                dst_offsets: [
                                    vk::Offset3D { x: dx0, y: 0, z: 0 },
                                    vk::Offset3D {
                                        x: dx1,
                                        y: dst_h,
                                        z: 1,
                                    },
                                ],
                            }
                        });
                        device.cmd_blit_image(
                            command,
                            source.image,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            dst.image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            &regions,
                            vk::Filter::LINEAR,
                        );
                        image_barrier(
                            &device,
                            command,
                            dst.image,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        );
                        dst.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                        let depth_bytes: Vec<u8> = head
                            .depth
                            .blocks()
                            .map(|(level, attached)| {
                                (level & 0x7f) | if attached { 0x80 } else { 0 }
                            })
                            .collect();
                        dst.meta = Some(HistoryMeta {
                            frame_revision: source.frame_revision,
                            shape,
                            depth_bytes,
                            eye_pos,
                            eye_quat,
                        });
                    }
                }
            }
            Ok(previous_us)
        }
    }

    /// Turns the dither of the final 8-bit write on or off, to compare.
    #[cfg(test)]
    pub(crate) fn set_dither(&mut self, on: bool) {
        self.dither = on;
    }

    /// Records the plain present of `source` (each eye stretched over its
    /// layer with the program's filter, like the blit it replaces, then
    /// dithered) into the swapchain image of `slot`, leaving it in
    /// `COLOR_ATTACHMENT_OPTIMAL`. Returns the GPU time of the previous
    /// recording of this slot, in µs.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn record_present(
        &mut self,
        command: vk::CommandBuffer,
        slot_index: usize,
        source: WarpSource,
    ) -> Result<Option<u32>, WarpError> {
        let extent = self.extent;
        let query_pool = self.query_pool;
        let timestamp_timing = self.timestamp_timing;
        let device = self.device.clone();
        let sampler = self.sampler;
        let dither = if self.dither { FLAG_DITHER } else { 0 };
        let slot = self
            .slots
            .get_mut(slot_index)
            .ok_or_else(|| WarpError::new("select slot", "index out of range"))?;
        let hist0_needs_init = self.history[0].layout == vk::ImageLayout::UNDEFINED;
        let hist0_image = self.history[0].image;
        // SAFETY: see the function contract.
        unsafe {
            let previous_us = take_timing(&device, query_pool, timestamp_timing, slot_index, slot);
            if hist0_needs_init {
                image_barrier(
                    &device,
                    command,
                    hist0_image,
                    vk::ImageLayout::UNDEFINED,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                );
                self.history[0].layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            }
            if slot.source_id != Some(source.source_id) {
                let image_info = [vk::DescriptorImageInfo::default()
                    .sampler(sampler)
                    .image_view(source.image_view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                device.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(slot.descriptor_set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&image_info)],
                    &[],
                );
                slot.source_id = Some(source.source_id);
            }
            source_barrier(
                &device,
                command,
                source.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            );
            if timestamp_timing.is_some() {
                device.cmd_reset_query_pool(command, query_pool, slot_index as u32 * 2, 2);
                device.cmd_write_timestamp(
                    command,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    query_pool,
                    slot_index as u32 * 2,
                );
            }
            let clear = [
                vk::ClearValue::default(),
                vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: 1.0,
                        stencil: 0,
                    },
                },
            ];
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            };
            let width = source.extent.width as f32;
            for eye in 0..2 {
                let (x0, x1) = source.eye_x[eye];
                let eye_w = (x1 - x0).max(1) as f32;
                let push = push_constants(
                    [x0 as f32 / width, 0.0, eye_w / width, 1.0],
                    [eye_w, source.extent.height as f32],
                    0.0,
                    1.0,
                    [0; 4],
                    dither,
                    head_push(eye_fov(source.foveation, eye), None, eye),
                );
                device.cmd_begin_render_pass(
                    command,
                    &vk::RenderPassBeginInfo::default()
                        .render_pass(self.render_pass)
                        .framebuffer(slot.framebuffers[eye])
                        .render_area(area)
                        .clear_values(&clear),
                    vk::SubpassContents::INLINE,
                );
                device.cmd_bind_pipeline(
                    command,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.present_pipeline,
                );
                device.cmd_bind_descriptor_sets(
                    command,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.pipeline_layout,
                    0,
                    &[slot.descriptor_set],
                    &[],
                );
                device.cmd_set_viewport(
                    command,
                    0,
                    &[vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: extent.width as f32,
                        height: extent.height as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    }],
                );
                device.cmd_set_scissor(command, 0, &[area]);
                device.cmd_push_constants(
                    command,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    &push,
                );
                device.cmd_draw(command, 6, 1, 0, 0);
                device.cmd_end_render_pass(command);
            }
            if timestamp_timing.is_some() {
                device.cmd_write_timestamp(
                    command,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    query_pool,
                    slot_index as u32 * 2 + 1,
                );
                slot.timing_pending = true;
            }
            source_barrier(
                &device,
                command,
                source.image,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            );
            Ok(previous_us)
        }
    }
}

/// Reads the previous GPU time of `slot` (µs), if its timestamps are pending.
///
/// # Safety
/// The previous submission that used `slot` has completed.
unsafe fn take_timing(
    device: &ash::Device,
    query_pool: vk::QueryPool,
    timestamp_timing: Option<(f32, u32)>,
    slot_index: usize,
    slot: &mut Slot,
) -> Option<u32> {
    let result = match (slot.timing_pending, timestamp_timing) {
        (true, Some((period, valid_bits))) => {
            let mut stamps = [0_u64; 2];
            // SAFETY: the queries were written by a completed submission.
            unsafe {
                device.get_query_pool_results(
                    query_pool,
                    slot_index as u32 * 2,
                    &mut stamps,
                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                )
            }
            .ok()
            .map(|()| {
                let mask = if valid_bits >= 64 {
                    u64::MAX
                } else {
                    (1_u64 << valid_bits) - 1
                };
                let ticks = stamps[1].wrapping_sub(stamps[0]) & mask;
                let ns = ticks as f64 * f64::from(period);
                (ns / 1_000.0).round().min(f64::from(u32::MAX)) as u32
            })
        }
        _ => None,
    };
    slot.timing_pending = false;
    result
}

/// Moves the side-by-side source between transfer-source and sampled layouts.
///
/// # Safety
/// `command` is recording and `image` is in `old` (layer 0, mip 0).
unsafe fn source_barrier(
    device: &ash::Device,
    command: vk::CommandBuffer,
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
) {
    let to_read = new == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
    let barrier = vk::ImageMemoryBarrier::default()
        .src_access_mask(if to_read {
            vk::AccessFlags::MEMORY_WRITE
        } else {
            vk::AccessFlags::SHADER_READ
        })
        .dst_access_mask(if to_read {
            vk::AccessFlags::SHADER_READ
        } else {
            vk::AccessFlags::TRANSFER_READ
        })
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(COLOR_LAYER_RANGE(0));
    let (src_stage, dst_stage) = if to_read {
        (
            vk::PipelineStageFlags::ALL_COMMANDS,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        )
    } else {
        (
            vk::PipelineStageFlags::FRAGMENT_SHADER,
            vk::PipelineStageFlags::ALL_COMMANDS,
        )
    };
    // SAFETY: see the function contract.
    unsafe {
        device.cmd_pipeline_barrier(
            command,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

/// Transitions a single-layer 2D history image between layouts.
///
/// # Safety
/// `command` is recording and `image` is in `old` (layer 0, mip 0).
unsafe fn image_barrier(
    device: &ash::Device,
    command: vk::CommandBuffer,
    image: vk::Image,
    old: vk::ImageLayout,
    new: vk::ImageLayout,
) {
    let (src_access, src_stage) = match old {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::TRANSFER,
        ),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::AccessFlags::SHADER_READ,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        ),
        _ => (
            vk::AccessFlags::empty(),
            vk::PipelineStageFlags::TOP_OF_PIPE,
        ),
    };
    let (dst_access, dst_stage) = match new {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
            vk::AccessFlags::TRANSFER_WRITE,
            vk::PipelineStageFlags::TRANSFER,
        ),
        _ => (
            vk::AccessFlags::SHADER_READ,
            vk::PipelineStageFlags::FRAGMENT_SHADER,
        ),
    };
    let barrier = vk::ImageMemoryBarrier::default()
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .old_layout(old)
        .new_layout(new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(COLOR_LAYER_RANGE(0));
    // SAFETY: see contract.
    unsafe {
        device.cmd_pipeline_barrier(
            command,
            src_stage,
            dst_stage,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[barrier],
        );
    }
}

/// Whether writes through a view of `format` are sRGB-encoded by the hardware.
pub(crate) fn is_srgb(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB | vk::Format::A8B8G8R8_SRGB_PACK32
    )
}

/// The eye's `fov`, tangents and movement; the last value is 1/m per depth
/// level, 0 for a field without depth.
fn head_push(fov: [f32; 4], head: Option<HeadShift<'_>>, eye: usize) -> [[f32; 4]; 3] {
    head.map_or([fov, [0.0; 4], [0.0; 4]], |head| {
        let [x, y, z] = head.moved[eye];
        let step = WIRE_MAX_INVERSE / f32::from(WIRE_DEPTH_TOP);
        [fov, head.tan[eye], [x, y, z, step]]
    })
}

fn push_constants(
    src_rect: [f32; 4],
    eye_px: [f32; 2],
    ratio: f32,
    inv_quant: f32,
    ints: [u32; 4],
    flags: u32,
    [fov, tan, moved]: [[f32; 4]; 3],
) -> [u8; PUSH_BYTES] {
    let mut bytes = [0_u8; PUSH_BYTES];
    let floats = src_rect.into_iter().chain(eye_px).chain([ratio, inv_quant]);
    for (i, value) in floats.enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (i, value) in ints.into_iter().enumerate() {
        bytes[32 + i * 4..36 + i * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[FLAGS_OFFSET..FLAGS_OFFSET + 4].copy_from_slice(&flags.to_le_bytes());
    for (i, value) in fov.into_iter().enumerate() {
        bytes[FOV_OFFSET + i * 4..FOV_OFFSET + 4 + i * 4].copy_from_slice(&value.to_le_bytes());
    }
    for (i, value) in tan.into_iter().chain(moved).enumerate() {
        bytes[HEAD_OFFSET + i * 4..HEAD_OFFSET + 4 + i * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

impl Drop for SswWarpProgram {
    fn drop(&mut self) {
        let device = &self.device;
        // SAFETY: the owner waits for the device to be idle (or for every
        // submission that used this program) before dropping it. Null
        // handles are ignored by Vulkan destroy calls.
        unsafe {
            for slot in self.slots.drain(..) {
                for framebuffer in slot.framebuffers {
                    device.destroy_framebuffer(framebuffer, None);
                }
                for view in slot.color_views {
                    device.destroy_image_view(view, None);
                }
                device.destroy_buffer(slot.buffer, None);
                if slot.memory != vk::DeviceMemory::null() {
                    device.free_memory(slot.memory, None);
                }
            }
            device.destroy_query_pool(self.query_pool, None);
            device.destroy_descriptor_pool(self.descriptor_pool, None);
            for hist in &self.history {
                device.destroy_image_view(hist.view, None);
                device.destroy_image(hist.image, None);
                if hist.memory != vk::DeviceMemory::null() {
                    device.free_memory(hist.memory, None);
                }
            }
            device.destroy_image_view(self.depth_view, None);
            device.destroy_image(self.depth_image, None);
            if self.depth_memory != vk::DeviceMemory::null() {
                device.free_memory(self.depth_memory, None);
            }
            device.destroy_sampler(self.sampler, None);
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline(self.inpaint_pipeline, None);
            device.destroy_pipeline(self.present_pipeline, None);
            for shader in self.shaders {
                device.destroy_shader_module(shader, None);
            }
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
            device.destroy_render_pass(self.render_pass, None);
        }
    }
}

#[cfg(test)]
mod gpu_tests {
    //! Runs the warp on the PC's GPU and compares it with
    //! `snail_ssw::mesh_warp`. Skipped (with a note) without a Vulkan device.

    use super::*;
    use snail_ssw::testscene::textured;
    use snail_ssw::{
        draw_mesh, mean_abs_diff, mesh_warp, reproject, DepthField, EyeIntrinsics, EyeMesh,
        FieldShape, HeadMotion, Plane,
    };

    const FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

    /// Depth, tangents and movement of an eye.
    type EyeShift = (WireDepth, [f32; 4], [f32; 3]);

    /// Hands, head with the distance between the eyes, and grips.
    type Hands = (HandField, (Rigid, f32), [Option<[Rigid; 2]>; 2]);

    struct Host {
        _entry: ash::Entry,
        instance: ash::Instance,
        device: ash::Device,
        queue: vk::Queue,
        family: u32,
        memory: vk::PhysicalDeviceMemoryProperties,
        /// Warp of the source eyes in the next recordings.
        foveation: std::cell::Cell<Option<FoveationParams>>,
        /// Depth and eye movement of the next recordings, both eyes alike.
        head: std::cell::RefCell<Option<EyeShift>>,
        /// Hands of the next recordings; they need `head`.
        hands: std::cell::RefCell<Option<Hands>>,
        /// Optional V3 depth-cut/inpaint/stick-turn parameters.
        v3: std::cell::Cell<Option<V3Shift>>,
        /// Format of the source and target images (UNORM unless a test sets it).
        format: std::cell::Cell<vk::Format>,
        timestamp_timing: Option<(f32, u32)>,
        name: String,
    }

    impl Host {
        fn new() -> Option<Self> {
            // SAFETY: loading the system Vulkan loader and creating a plain
            // instance and device; everything is destroyed in Drop.
            unsafe {
                let entry = ash::Entry::load().ok()?;
                let app =
                    vk::ApplicationInfo::default().api_version(vk::make_api_version(0, 1, 1, 0));
                let instance = entry
                    .create_instance(
                        &vk::InstanceCreateInfo::default().application_info(&app),
                        None,
                    )
                    .ok()?;
                let found = instance
                    .enumerate_physical_devices()
                    .ok()?
                    .into_iter()
                    .find_map(|physical| {
                        instance
                            .get_physical_device_queue_family_properties(physical)
                            .iter()
                            .position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                            .map(|family| (physical, family as u32))
                    });
                let Some((physical, family)) = found else {
                    instance.destroy_instance(None);
                    return None;
                };
                let priorities = [1.0];
                let queues = [vk::DeviceQueueCreateInfo::default()
                    .queue_family_index(family)
                    .queue_priorities(&priorities)];
                let Ok(device) = instance.create_device(
                    physical,
                    &vk::DeviceCreateInfo::default().queue_create_infos(&queues),
                    None,
                ) else {
                    instance.destroy_instance(None);
                    return None;
                };
                let properties = instance.get_physical_device_properties(physical);
                let valid_bits = instance.get_physical_device_queue_family_properties(physical)
                    [family as usize]
                    .timestamp_valid_bits;
                Some(Self {
                    queue: device.get_device_queue(family, 0),
                    memory: instance.get_physical_device_memory_properties(physical),
                    format: std::cell::Cell::new(FORMAT),
                    foveation: std::cell::Cell::new(None),
                    head: std::cell::RefCell::new(None),
                    hands: std::cell::RefCell::new(None),
                    v3: std::cell::Cell::new(None),
                    timestamp_timing: (valid_bits > 0)
                        .then_some((properties.limits.timestamp_period, valid_bits)),
                    name: properties
                        .device_name_as_c_str()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    _entry: entry,
                    instance,
                    device,
                    family,
                })
            }
        }

        unsafe fn image(
            &self,
            width: u32,
            height: u32,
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
                            .format(self.format.get())
                            .extent(vk::Extent3D {
                                width,
                                height,
                                depth: 1,
                            })
                            .mip_levels(1)
                            .array_layers(layers)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .tiling(vk::ImageTiling::OPTIMAL)
                            .usage(usage)
                            .initial_layout(vk::ImageLayout::UNDEFINED),
                        None,
                    )
                    .unwrap();
                let req = self.device.get_image_memory_requirements(image);
                let index = memory_type(
                    &self.memory,
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                )
                .unwrap();
                let memory = self
                    .device
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(index),
                        None,
                    )
                    .unwrap();
                self.device.bind_image_memory(image, memory, 0).unwrap();
                (image, memory)
            }
        }

        unsafe fn buffer(&self, bytes: u64) -> (vk::Buffer, vk::DeviceMemory, *mut u8) {
            // SAFETY: plain creation on the live test device.
            unsafe {
                let buffer = self
                    .device
                    .create_buffer(
                        &vk::BufferCreateInfo::default().size(bytes).usage(
                            vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST,
                        ),
                        None,
                    )
                    .unwrap();
                let req = self.device.get_buffer_memory_requirements(buffer);
                let index = memory_type(
                    &self.memory,
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
                .unwrap();
                let memory = self
                    .device
                    .allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(index),
                        None,
                    )
                    .unwrap();
                self.device.bind_buffer_memory(buffer, memory, 0).unwrap();
                let mapped = self
                    .device
                    .map_memory(memory, 0, bytes, vk::MemoryMapFlags::empty())
                    .unwrap()
                    .cast();
                (buffer, memory, mapped)
            }
        }

        /// Warps the side-by-side `eyes` (grey) into a swapchain of `dst_extent`
        /// and reads both layers back.
        fn warp_to(
            &self,
            eyes: [&Plane; 2],
            dst_extent: (u32, u32),
            field: &MotionField,
            ratio: f32,
            present: Option<bool>,
        ) -> ([Plane; 2], Option<u32>) {
            let (w, h) = (
                eyes[0].view().width() as u32,
                eyes[0].view().height() as u32,
            );
            let (dw, dh) = dst_extent;
            let device = &self.device;
            let layer = |l| vk::ImageSubresourceLayers {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                mip_level: 0,
                base_array_layer: l,
                layer_count: 1,
            };
            let barrier = |image, old, new, src, dst, layers| {
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(src)
                    .dst_access_mask(dst)
                    .old_layout(old)
                    .new_layout(new)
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
            // SAFETY: test-only objects on the live device; the queue is idle
            // before anything is read back or destroyed.
            unsafe {
                let (source, source_memory) = self.image(
                    2 * w,
                    h,
                    1,
                    vk::ImageUsageFlags::SAMPLED
                        | vk::ImageUsageFlags::TRANSFER_DST
                        | vk::ImageUsageFlags::TRANSFER_SRC,
                );
                let source_view = device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(source)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(self.format.get())
                            .subresource_range(COLOR_LAYER_RANGE(0)),
                        None,
                    )
                    .unwrap();
                let (target, target_memory) = self.image(
                    dw,
                    dh,
                    2,
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                );
                let src_bytes = u64::from(2 * w * h * 4);
                let dst_bytes = u64::from(2 * dw * dh * 4);
                let (staging, staging_memory, mapped) = self.buffer(src_bytes.max(dst_bytes));
                let pixels =
                    std::slice::from_raw_parts_mut(mapped, src_bytes.max(dst_bytes) as usize);
                for y in 0..h as usize {
                    for x in 0..2 * w as usize {
                        let eye = x / w as usize;
                        let v = eyes[eye].view().at(x % w as usize, y);
                        let i = (y * 2 * w as usize + x) * 4;
                        pixels[i..i + 4].copy_from_slice(&[v, v, v, 255]);
                    }
                }
                let mut program = SswWarpProgram::new(
                    device,
                    &self.memory,
                    self.format.get(),
                    vk::Extent2D {
                        width: dw,
                        height: dh,
                    },
                    &[target],
                    vk::Filter::LINEAR,
                    self.timestamp_timing,
                )
                .unwrap();
                let pool = device
                    .create_command_pool(
                        &vk::CommandPoolCreateInfo::default().queue_family_index(self.family),
                        None,
                    )
                    .unwrap();
                let command = device
                    .allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(pool)
                            .command_buffer_count(1),
                    )
                    .unwrap()[0];
                let mut gpu_us = None;
                for pass in 0..2 {
                    device
                        .reset_command_pool(pool, vk::CommandPoolResetFlags::empty())
                        .unwrap();
                    device
                        .begin_command_buffer(command, &vk::CommandBufferBeginInfo::default())
                        .unwrap();
                    device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier(
                            source,
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::AccessFlags::empty(),
                            vk::AccessFlags::TRANSFER_WRITE,
                            1,
                        )],
                    );
                    device.cmd_copy_buffer_to_image(
                        command,
                        staging,
                        source,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(layer(0))
                            .image_extent(vk::Extent3D {
                                width: 2 * w,
                                height: h,
                                depth: 1,
                            })],
                    );
                    device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier(
                            source,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::AccessFlags::TRANSFER_WRITE,
                            vk::AccessFlags::TRANSFER_READ,
                            1,
                        )],
                    );
                    let source_desc = WarpSource {
                        source_id: 1,
                        frame_revision: 1,
                        image: source,
                        image_view: source_view,
                        extent: vk::Extent2D {
                            width: 2 * w,
                            height: h,
                        },
                        eye_x: [(0, w as i32), (w as i32, 2 * w as i32)],
                        foveation: self.foveation.get(),
                    };
                    let previous = match present {
                        Some(dither) => {
                            program.set_dither(dither);
                            program.record_present(command, 0, source_desc)
                        }
                        None => {
                            let head = self.head.borrow();
                            let hands = self.hands.borrow();
                            let hands = hands.as_ref().map(|(field, head, grips)| HandShift {
                                field,
                                head: *head,
                                grips: *grips,
                            });
                            let head = head.as_ref().map(|(depth, tan, moved)| HeadShift {
                                depth,
                                tan: [*tan; 2],
                                moved: [*moved; 2],
                                hands,
                                v3: self.v3.get(),
                            });
                            program.record(command, 0, source_desc, field, ratio, head)
                        }
                    }
                    .unwrap();
                    if pass == 1 {
                        gpu_us = previous;
                    }
                    device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier(
                            target,
                            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                            vk::AccessFlags::TRANSFER_READ,
                            2,
                        )],
                    );
                    let half = u64::from(dw * dh * 4);
                    let copies = [0, 1].map(|l| {
                        vk::BufferImageCopy::default()
                            .buffer_offset(half * u64::from(l))
                            .image_subresource(layer(l))
                            .image_extent(vk::Extent3D {
                                width: dw,
                                height: dh,
                                depth: 1,
                            })
                    });
                    device.cmd_copy_image_to_buffer(
                        command,
                        target,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        staging,
                        &copies,
                    );
                    device.end_command_buffer(command).unwrap();
                    let commands = [command];
                    device
                        .queue_submit(
                            self.queue,
                            &[vk::SubmitInfo::default().command_buffers(&commands)],
                            vk::Fence::null(),
                        )
                        .unwrap();
                    device.queue_wait_idle(self.queue).unwrap();
                    if pass == 0 {
                        // Restore the source pixels the readback overwrote.
                        for y in 0..h as usize {
                            for x in 0..2 * w as usize {
                                let eye = x / w as usize;
                                let v = eyes[eye].view().at(x % w as usize, y);
                                let i = (y * 2 * w as usize + x) * 4;
                                pixels[i..i + 4].copy_from_slice(&[v, v, v, 255]);
                            }
                        }
                    }
                }
                let out = [0, 1].map(|l| {
                    let base = l * (dw * dh * 4) as usize;
                    Plane::from_fn(dw as usize, dh as usize, |x, y| {
                        pixels[base + (y * dw as usize + x) * 4]
                    })
                    .unwrap()
                });
                drop(program);
                device.destroy_command_pool(pool, None);
                device.destroy_buffer(staging, None);
                device.free_memory(staging_memory, None);
                device.destroy_image(target, None);
                device.free_memory(target_memory, None);
                device.destroy_image_view(source_view, None);
                device.destroy_image(source, None);
                device.free_memory(source_memory, None);
                (out, gpu_us)
            }
        }

        /// Warps the side-by-side `eyes` (grey) at 1:1 extent and reads both layers back.
        fn warp(
            &self,
            eyes: [&Plane; 2],
            field: &MotionField,
            ratio: f32,
        ) -> ([Plane; 2], Option<u32>) {
            let (w, h) = (
                eyes[0].view().width() as u32,
                eyes[0].view().height() as u32,
            );
            self.warp_to(eyes, (w, h), field, ratio, None)
        }

        /// The present pass (C3) of `eyes` stretched to `dst_extent`.
        fn present(
            &self,
            eyes: [&Plane; 2],
            dst_extent: (u32, u32),
            dither: bool,
        ) -> ([Plane; 2], Option<u32>) {
            let (w, h) = (eyes[0].view().width(), eyes[0].view().height());
            let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
            let field = MotionField::zeroed(shape);
            self.warp_to(eyes, dst_extent, &field, 0.0, Some(dither))
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            // SAFETY: every child object was destroyed in `warp`.
            unsafe {
                let _ = self.device.device_wait_idle();
                self.device.destroy_device(None);
                self.instance.destroy_instance(None);
            }
        }
    }

    /// A field with two objects moving in opposite directions per eye, a
    /// zero border ring and some unconfident blocks.
    fn scene_field(shape: FieldShape) -> MotionField {
        let mut field = MotionField::zeroed(shape);
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        for eye in 0..2 {
            for by in 1..gh - 1 {
                for bx in 1..gw - 1 {
                    let (v, c) = if (3..8).contains(&bx) && (2..6).contains(&by) {
                        ([20, -6], 3)
                    } else if (9..13).contains(&bx) && (4..9).contains(&by) {
                        ([-14, 10], 2)
                    } else if (bx + by + eye) % 7 == 0 {
                        ([60, 60], 0)
                    } else if by < gh / 2 {
                        // Static and certain (text), then static but flat.
                        ([0, 0], if bx % 5 == 0 { 1 } else { 3 })
                    } else {
                        ([2, 1], 3)
                    };
                    let v = if eye == 1 { [v[0] / 2, v[1]] } else { v };
                    field.set(eye, bx, by, v, c);
                }
            }
        }
        field
    }

    #[test]
    fn gpu_warp_matches_the_cpu_reference() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: SSW warp GPU test skipped");
            return;
        };
        let (w, h) = (256, 176);
        let eyes = [
            textured(w, h, [0.0, 0.0], 11),
            textured(w, h, [3.0, 0.0], 12),
        ];
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let field = scene_field(shape);
        // Not round: an edge landing exactly on pixel centers would be decided
        // by the rasterization rule, which the CPU reference does not copy.
        for ratio in [0.47_f32, 0.93, 1.41] {
            let (gpu, timing) = host.warp([&eyes[0], &eyes[1]], &field, ratio);
            for eye in 0..2 {
                let cpu = mesh_warp(eyes[eye].view(), &field, eye, 1.0, ratio);
                let mad = mean_abs_diff(gpu[eye].view(), cpu.view());
                let off = (0..h)
                    .flat_map(|y| (0..w).map(move |x| (x, y)))
                    .filter(|&(x, y)| gpu[eye].view().at(x, y).abs_diff(cpu.view().at(x, y)) > 8)
                    .count();
                eprintln!(
                    "{}: ratio {ratio} eye {eye}: mean |GPU−CPU| = {mad:.3}, {off} px > 8 levels, gpu {:?} µs",
                    host.name, timing
                );
                assert!(mad < 0.6, "mean abs diff {mad}");
                // Edge pixels of folds may resolve differently (rasterization
                // rules differ from the CPU's); keep them rare.
                assert!(off * 1000 < w * h, "{off} pixels differ");
            }
            // The objects really moved: the warp is not the identity.
            assert!(mean_abs_diff(gpu[0].view(), eyes[0].view()) > 1.0);
        }
    }

    const TAN: [f32; 4] = [-1.1, 0.9, 1.0, -1.05];

    fn intrinsics(width: usize, height: usize) -> EyeIntrinsics {
        let [tan_left, tan_right, tan_up, tan_down] = TAN;
        EyeIntrinsics {
            tan_left,
            tan_right,
            tan_up,
            tan_down,
            width,
            height,
        }
    }

    /// Depth of the V2 fields: the parallax of the head on every block, what
    /// goes with it left alone, and the nearest in front.
    #[test]
    fn gpu_warp_with_depth_matches_the_cpu_reference() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: SSW warp GPU test skipped");
            return;
        };
        let (w, h) = (256, 176);
        let eyes = [
            textured(w, h, [0.0, 0.0], 11),
            textured(w, h, [3.0, 0.0], 12),
        ];
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let field = scene_field(shape);
        // A slanted wall with something near, and a corner of the player.
        let gw = usize::from(shape.grid_w());
        let inverse = (0..shape.blocks())
            .map(|i| match (i % gw, i / gw % usize::from(shape.grid_h())) {
                (4..=7, 2..=5) => 2.5,
                (x, _) => 0.2 + x as f32 * 0.03,
            })
            .collect();
        let mut bytes = Vec::new();
        let world = WireDepth::new(&DepthField::from_parts(shape, inverse).unwrap(), shape);
        // Through the wire, with the head bits of the last row set.
        bytes.extend(snail_ssw::encode_with_depth(
            &field,
            &world,
            snail_ssw::Encoding::Raw,
        ));
        let last = bytes.len() - 1;
        bytes[last - 1] = 0xff;
        let (_, depth) =
            snail_ssw::decode_with_depth(shape, snail_ssw::Encoding::Raw, &bytes).unwrap();
        assert!(depth.blocks().any(|(_, attached)| attached));
        let decoded = depth.field();
        let k = intrinsics(w, h);
        for translation in [[0.013, -0.006, 0.009], [-0.03, 0.01, -0.02]] {
            host.head.replace(Some((depth.clone(), TAN, translation)));
            for ratio in [0.0_f32, 0.47, 0.93] {
                let (gpu, timing) = host.warp([&eyes[0], &eyes[1]], &field, ratio);
                for eye in 0..2 {
                    let head = HeadMotion {
                        depth: &decoded,
                        intrinsics: k,
                        translation,
                    };
                    let mesh = EyeMesh::new(&field, eye, [w, h], 1.0, ratio, Some(&head), None);
                    let cpu = draw_mesh(eyes[eye].view(), &mesh);
                    let mad = mean_abs_diff(gpu[eye].view(), cpu.view());
                    let off = (0..h)
                        .flat_map(|y| (0..w).map(move |x| (x, y)))
                        .filter(|&(x, y)| {
                            gpu[eye].view().at(x, y).abs_diff(cpu.view().at(x, y)) > 8
                        })
                        .count();
                    eprintln!("depth, ratio {ratio} eye {eye}: mean {mad:.3}, {off} px > 8, gpu {timing:?} µs");
                    assert!(mad < 0.6, "mean abs diff {mad}");
                    assert!(off * 1000 < w * h, "{off} pixels differ");
                    // Even without waiting (`ratio` 0) the world moved.
                    assert!(mean_abs_diff(gpu[eye].view(), eyes[eye].view()) > 1.0);
                }
            }
        }
        // The head has not moved: nothing to do.
        host.head.replace(Some((depth, TAN, [0.0; 3])));
        let (gpu, _) = host.warp([&eyes[0], &eyes[1]], &field, 0.0);
        for eye in 0..2 {
            assert!(mean_abs_diff(gpu[eye].view(), eyes[eye].view()) < 0.02);
        }
        host.head.replace(None);
    }

    /// A field of `shape` with a hand of each side, over a wall 2 m away.
    fn field_with_hands(shape: FieldShape) -> (MotionField, WireDepth, HandField) {
        let blocks = shape.blocks();
        let gw = usize::from(shape.grid_w());
        let field = scene_field(shape);
        let wall = DepthField::from_parts(shape, vec![0.5; blocks]).unwrap();
        let mut bytes = snail_ssw::encode_with_depth(
            &field,
            &WireDepth::new(&wall, shape),
            snail_ssw::Encoding::Raw,
        );
        bytes.push(14);
        for grip_x in [60.0_f32, 190.0] {
            // Inverse depth, arm, shift, bend and where the eyes see the grip.
            for v in [
                2.5, 0.02, 0.0, 0.01, 0.1, 3.0, -2.0, 0.02, -0.01, 0.0, 0.01_f32,
            ] {
                bytes.extend(v.to_le_bytes());
            }
            for v in [grip_x, 90.0, grip_x, 90.0] {
                bytes.extend(v.to_le_bytes());
            }
        }
        let mut masks = [vec![0u8; blocks.div_ceil(8)], vec![0u8; blocks.div_ceil(8)]];
        for i in 0..blocks {
            let (x, y) = (
                i % shape.blocks_per_eye() % gw,
                i % shape.blocks_per_eye() / gw,
            );
            let right = (10..=12).contains(&x);
            if (right || (3..=5).contains(&x)) && (4..=7).contains(&y) {
                masks[0][i / 8] |= 1 << (i % 8);
                masks[1][i / 8] |= u8::from(right) << (i % 8);
            }
        }
        bytes.extend(masks.concat());
        snail_ssw::decode_with_hands(shape, snail_ssw::Encoding::Raw, &bytes).unwrap()
    }

    /// The hands go where the controllers went, also farther than a byte reaches,
    /// and one without a controller moves like the field says.
    #[test]
    fn gpu_warp_with_hands_matches_the_cpu_reference() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: SSW hands GPU test skipped");
            return;
        };
        let (w, h) = (256, 176);
        let eyes = [
            textured(w, h, [0.0, 0.0], 21),
            textured(w, h, [3.0, 0.0], 22),
        ];
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let (field, depth, hands) = field_with_hands(shape);
        let k = intrinsics(w, h);
        let head = (([0.0, 1.6, 0.0], Quat::IDENTITY), 0.064);
        let turned = Quat([0.0, 0.0, 0.05, (1.0_f32 - 0.05 * 0.05).sqrt()]);
        let grip = |x: f32, y: f32, q| ([x, y, -0.4], q);
        let still = grip(-0.15, 1.5, Quat::IDENTITY);
        let slow = Some([still, grip(-0.12, 1.52, turned)]);
        let right = grip(0.15, 1.5, Quat::IDENTITY);
        let fast = Some([right, grip(-0.05, 1.45, turned)]);
        let translation = [0.013, -0.006, 0.009];
        host.head.replace(Some((depth.clone(), TAN, translation)));
        for (grips, ratio) in [
            ([slow, fast], 0.47_f32),
            ([slow, None], 0.93),
            ([slow, fast], 0.0),
        ] {
            host.hands.replace(Some((hands.clone(), head, grips)));
            let (gpu, _) = host.warp([&eyes[0], &eyes[1]], &field, ratio);
            let steered = hands.steered(&field, &[k; 2], head, &grips, ratio);
            let mut placed = depth.field();
            hands.place(&mut placed);
            let longest = steered
                .vectors
                .iter()
                .map(|v| v[0].abs())
                .fold(0.0, f32::max);
            assert_eq!(
                longest > 64.0,
                grips[1].is_some() && ratio > 0.0,
                "{longest}"
            );
            for eye in 0..2 {
                let head = HeadMotion {
                    depth: &placed,
                    intrinsics: k,
                    translation,
                };
                let mesh =
                    EyeMesh::new(&field, eye, [w, h], 1.0, ratio, Some(&head), Some(&steered));
                let cpu = draw_mesh(eyes[eye].view(), &mesh);
                let mad = mean_abs_diff(gpu[eye].view(), cpu.view());
                eprintln!("hands, ratio {ratio} eye {eye}: mean {mad:.3}, longest {longest:.0}");
                assert!(mad < 0.8, "mean abs diff {mad}");
            }
        }
        host.hands.replace(None);
        host.head.replace(None);
    }

    /// The parallax is worked out where things are seen, not in the squeezed
    /// pixels of a foveated stream.
    #[test]
    fn parallax_of_a_foveated_frame_is_the_real_one() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: foveation GPU test skipped");
            return;
        };
        let (w, h) = (512_usize, 352_usize);
        let foveation = FoveationParams {
            center_left: [0.535, 0.48],
            center_right: [0.465, 0.48],
            edge_ratio: [0.45, 0.55],
        };
        let encoded = Plane::from_fn(w, h, |x, y| {
            (128.0 + 90.0 * (x as f32 / 17.0).sin() * (y as f32 / 19.0).cos()).round() as u8
        })
        .unwrap();
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let wall = DepthField::from_parts(shape, vec![1.0; shape.blocks()]).unwrap();
        let depth = WireDepth::new(&wall, shape);
        let inverse = depth.field().inverse()[0];
        let moved = [0.02, 0.01, 0.0];
        host.foveation.set(Some(foveation));
        host.head.replace(Some((depth, TAN, moved)));
        let (warped, _) = host.warp([&encoded, &encoded], &MotionField::zeroed(shape), 0.5);
        let k = intrinsics(w, h);
        for (eye, plane) in warped.iter().enumerate() {
            let mut worst = 0.0_f32;
            for (x, y) in (24..h - 24).flat_map(|y| (24..w - 24).map(move |x| (x, y))) {
                // Where this pixel was before the eye moved: a wall facing the
                // eyes, so going back is the opposite step.
                let at = [x as f32 + 0.5, y as f32 + 0.5];
                let from = reproject(&k, &k, at, inverse, moved.map(|c| -c)).unwrap();
                let uv = foveation.warp(eye == 1, [from[0] / w as f32, from[1] / h as f32]);
                let want = encoded.view().sample(uv[0] * w as f32, uv[1] * h as f32);
                worst = worst.max((f32::from(plane.view().at(x, y)) - want).abs());
            }
            eprintln!("foveated parallax, eye {eye}: worst {worst:.2} levels");
            assert!(worst <= 3.0, "eye {eye}: {worst} levels");
        }
        host.foveation.set(None);
        host.head.replace(None);
    }

    #[test]
    fn zero_ratio_is_the_identity_on_the_gpu() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: SSW warp GPU test skipped");
            return;
        };
        let (w, h) = (128, 96);
        let eyes = [textured(w, h, [0.0, 0.0], 3), textured(w, h, [1.0, 2.0], 4)];
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let (gpu, _) = host.warp([&eyes[0], &eyes[1]], &scene_field(shape), 0.0);
        for eye in 0..2 {
            assert_eq!(gpu[eye], eyes[eye], "eye {eye}");
        }
    }

    /// A foveated stream comes out linear: the present pass samples the
    /// encoded eye at `warp(p)`, and the mesh agrees with it on static and on
    /// moving blocks, although the field is measured in encoded pixels.
    #[test]
    fn foveated_eyes_are_presented_linear() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: foveation GPU test skipped");
            return;
        };
        let (w, h) = (256_usize, 176_usize);
        let foveation = FoveationParams {
            center_left: [0.535, 0.48],
            center_right: [0.465, 0.48],
            edge_ratio: [0.45, 0.55],
        };
        let smooth = |x: usize, y: usize| {
            (128.0 + 90.0 * (x as f32 / 9.0).sin() * (y as f32 / 11.0).cos()).round() as u8
        };
        let encoded = Plane::from_fn(w, h, smooth).unwrap();
        // What a linear eye shows at pixel (x, y) when the encoded image is
        // displaced by `shift` pixels.
        let expected = |eye: usize, x: usize, y: usize, shift: f32| {
            let linear = [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32];
            let at = foveation.warp(eye == 1, linear);
            encoded
                .view()
                .sample(at[0] * w as f32 - shift, at[1] * h as f32)
        };
        // Largest difference away from the edges, where moved pixels enter.
        let worst = |plane: &Plane, eye: usize, shift: f32| {
            (16..h - 16)
                .flat_map(|y| (16..w - 16).map(move |x| (x, y)))
                .map(|(x, y)| (f32::from(plane.view().at(x, y)) - expected(eye, x, y, shift)).abs())
                .fold(0.0_f32, f32::max)
        };
        host.foveation.set(Some(foveation));
        let (presented, _) = host.present([&encoded, &encoded], (w as u32, h as u32), false);
        for (eye, plane) in presented.iter().enumerate() {
            let error = worst(plane, eye, 0.0);
            assert!(error <= 2.0, "present, eye {eye}: {error} levels");
            // Without the unwarp this would be far off.
            assert!(mean_abs_diff(plane.view(), encoded.view()) > 10.0);
        }
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        // Every block moves 8 wire units = 4 encoded pixels to the right.
        let mut moving = MotionField::zeroed(shape);
        for eye in 0..2 {
            for by in 0..usize::from(shape.grid_h()) {
                for bx in 0..usize::from(shape.grid_w()) {
                    moving.set(eye, bx, by, [8, 0], 3);
                }
            }
        }
        let still = MotionField::zeroed(shape);
        for (field, shift, limit) in [(&still, 0.0, 2.0), (&moving, 4.0, 6.0)] {
            let (warped, _) = host.warp([&encoded, &encoded], field, 1.0);
            for (eye, plane) in warped.iter().enumerate() {
                let error = worst(plane, eye, shift);
                assert!(
                    error <= limit,
                    "mesh shift {shift}, eye {eye}: {error} levels"
                );
            }
        }
        host.foveation.set(None);
    }

    #[test]
    fn upscaled_sbs_warp_does_not_bleed_across_eye_seam() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: SSW warp GPU test skipped");
            return;
        };
        let (w, h) = (128, 96);
        let (dw, dh) = (160, 120);
        let left = Plane::from_fn(w, h, |_, _| 20).unwrap();
        let right = Plane::from_fn(w, h, |_, _| 240).unwrap();
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let (gpu, _) = host.warp_to(
            [&left, &right],
            (dw as u32, dh as u32),
            &scene_field(shape),
            0.5,
            None,
        );
        for y in 0..dh {
            assert_eq!(gpu[0].view().at(dw - 1, y), 20, "left eye bled at y={y}");
            assert_eq!(gpu[1].view().at(0, y), 240, "right eye bled at y={y}");
        }
    }

    #[test]
    fn present_with_dither_keeps_exact_levels() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: present GPU test skipped");
            return;
        };
        let (w, h) = (128, 96);
        let eyes = [textured(w, h, [0.0, 0.0], 5), textured(w, h, [2.0, 1.0], 6)];
        for dither in [false, true] {
            let (gpu, timing) = host.present([&eyes[0], &eyes[1]], (w as u32, h as u32), dither);
            eprintln!(
                "{}: present 1:1 dither {dither}: gpu {timing:?} µs",
                host.name
            );
            for eye in 0..2 {
                assert_eq!(gpu[eye], eyes[eye], "eye {eye}, dither {dither}");
            }
        }
    }

    #[test]
    fn present_dither_follows_a_smooth_gradient() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: present GPU test skipped");
            return;
        };
        // A dark ramp one level per source column, stretched 8x: the linear
        // filter makes values between 8-bit levels, which the plain write
        // rounds into 8-px steps.
        let (w, h) = (24, 8);
        let (dw, dh) = (w as u32 * 8, 64);
        let ramp = Plane::from_fn(w, h, |x, _| 20 + x as u8).unwrap();
        let expected = |x: u32| {
            let u = (x as f64 + 0.5) / f64::from(dw) * w as f64 - 0.5;
            20.0 + u.clamp(0.0, (w - 1) as f64)
        };
        let column_error = |plane: &Plane| {
            let mut sum = 0.0;
            for x in 0..dw {
                let mean = (0..dh)
                    .map(|y| f64::from(plane.view().at(x as usize, y as usize)))
                    .sum::<f64>()
                    / f64::from(dh);
                sum += (mean - expected(x)).abs();
            }
            sum / f64::from(dw)
        };
        let (plain, _) = host.present([&ramp, &ramp], (dw, dh), false);
        let (dithered, _) = host.present([&ramp, &ramp], (dw, dh), true);
        let (plain_error, dithered_error) = (column_error(&plain[0]), column_error(&dithered[0]));
        eprintln!(
            "{}: column mean error: plain {plain_error:.3} levels, dithered {dithered_error:.3}",
            host.name
        );
        // Plain rounding is off by ~0.25 level on average; dither keeps the
        // local mean on the true value.
        assert!(plain_error > 0.15, "plain {plain_error}");
        assert!(
            dithered_error < plain_error / 2.0,
            "dithered {dithered_error}"
        );
        // Never more than one level away from the true value.
        for x in 0..dw {
            for y in 0..dh {
                let v = f64::from(dithered[0].view().at(x as usize, y as usize));
                assert!((v - expected(x)).abs() <= 1.0, "x={x} y={y} v={v}");
            }
        }
    }

    #[test]
    fn present_dither_on_an_srgb_swapchain() {
        let Some(host) = Host::new() else {
            eprintln!("no Vulkan device: present GPU test skipped");
            return;
        };
        // As on the headset: the sampled source decodes sRGB to linear and
        // the _SRGB target encodes on write, so the dither runs in the
        // encoded domain (SRGB_TARGET).
        host.format.set(vk::Format::R8G8B8A8_SRGB);
        let (w, h) = (96, 64);
        let eyes = [textured(w, h, [0.0, 0.0], 7), textured(w, h, [1.0, 3.0], 8)];
        // Exact levels: the sRGB round trips of shader and hardware are not
        // exact, so some pixels move by one level, never more, with a small
        // bias.
        let (plain, _) = host.present([&eyes[0], &eyes[1]], (w as u32, h as u32), false);
        let (gpu, _) = host.present([&eyes[0], &eyes[1]], (w as u32, h as u32), true);
        for eye in 0..2 {
            assert_eq!(plain[eye], eyes[eye], "eye {eye} without dither");
            let mut moved = 0_usize;
            let mut bias = 0_i64;
            for y in 0..h {
                for x in 0..w {
                    let (out, src) = (gpu[eye].view().at(x, y), eyes[eye].view().at(x, y));
                    assert!(
                        out.abs_diff(src) <= 1,
                        "eye {eye} x={x} y={y}: {out} vs {src}"
                    );
                    moved += usize::from(out != src);
                    bias += i64::from(out) - i64::from(src);
                }
            }
            eprintln!(
                "{}: sRGB exact levels, eye {eye}: {moved} px moved, bias {bias}",
                host.name
            );
            // Measured on the A750: ~7 % of pixels move by one (its sRGB
            // sampler decode is not exact), no bias; real decoded video is
            // almost never exactly on a level anyway.
            assert!(moved * 100 < w * h * 15, "{moved} px moved");
            assert!(bias.unsigned_abs() as usize * 10 < w * h, "bias {bias}");
        }
        // A dark ramp stretched 8x: the filter mixes in linear light, so the
        // reference is the encoded mix of the two decoded neighbors.
        let (rw, rh) = (16, 8);
        let (dw, dh) = (rw as u32 * 8, 64);
        let ramp = Plane::from_fn(rw, rh, |x, _| 10 + 2 * x as u8).unwrap();
        let decode = |v: f64| {
            let s = v / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let encode = |c: f64| {
            let s = if c <= 0.0031308 {
                c * 12.92
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            s * 255.0
        };
        let expected = |x: u32| {
            let u =
                ((x as f64 + 0.5) / f64::from(dw) * rw as f64 - 0.5).clamp(0.0, (rw - 1) as f64);
            let (i, f) = (u.floor(), u.fract());
            let a = decode(10.0 + 2.0 * i);
            let b = decode(10.0 + 2.0 * (i + 1.0).min((rw - 1) as f64));
            encode(a + (b - a) * f)
        };
        let column_error = |plane: &Plane| {
            (0..dw)
                .map(|x| {
                    let mean = (0..dh)
                        .map(|y| f64::from(plane.view().at(x as usize, y as usize)))
                        .sum::<f64>()
                        / f64::from(dh);
                    (mean - expected(x)).abs()
                })
                .sum::<f64>()
                / f64::from(dw)
        };
        let (plain, _) = host.present([&ramp, &ramp], (dw, dh), false);
        let (dithered, _) = host.present([&ramp, &ramp], (dw, dh), true);
        let (plain_error, dithered_error) = (column_error(&plain[0]), column_error(&dithered[0]));
        eprintln!(
            "{}: sRGB column mean error: plain {plain_error:.3} levels, dithered {dithered_error:.3}",
            host.name
        );
        assert!(
            dithered_error < plain_error / 2.0,
            "plain {plain_error}, dithered {dithered_error}"
        );
    }

    #[test]
    fn gpu_v3_depth_cut_and_other_eye_inpaint_matches_cpu_reference() {
        let Some(host) = Host::new() else {
            eprintln!("skipping GPU V3 test: no Vulkan graphics device");
            return;
        };
        // 640x480 with 16-px motion blocks matches ssw-lab's room scale and
        // WireDepth's 32-px depth grid (~20x15 depth blocks, stereo disparity > 1 depth block).
        let (w, h) = (640usize, 480usize);
        let block = 16usize;
        let shape =
            FieldShape::new(2, (w / block) as u8, (h / block) as u8, block as u8, 2).unwrap();
        let k = EyeIntrinsics::symmetric(1.0, w, h);
        let tan = [k.tan_left, k.tan_right, k.tan_up, k.tan_down];
        let ipd = 0.064_f32;
        let bg_z = 3.0_f32;
        let fg_z = 0.45_f32;

        let render = |eye_pos: [f32; 3]| -> Plane {
            Plane::from_fn(w, h, |x, y| {
                let tx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
                let ty = 1.0 - (y as f32 + 0.5) / h as f32 * 2.0;
                let fx = eye_pos[0] + tx * fg_z;
                let fy = eye_pos[1] + ty * fg_z;
                if (-0.12..=0.12).contains(&fx) && (-0.12..=0.12).contains(&fy) {
                    230
                } else {
                    let bx = ((eye_pos[0] + tx * bg_z) * 10.0).floor() as i32;
                    let by = ((eye_pos[1] + ty * bg_z) * 10.0).floor() as i32;
                    if (bx + by).rem_euclid(2) == 0 {
                        55
                    } else {
                        165
                    }
                }
            })
            .unwrap()
        };

        let left_src = render([-ipd * 0.5, 0.0, 0.0]);
        let right_src = render([ipd * 0.5, 0.0, 0.0]);
        let mut inv = vec![1.0 / bg_z; shape.blocks()];
        for eye in 0..2 {
            let ex = if eye == 0 { -ipd * 0.5 } else { ipd * 0.5 };
            for by in 0..usize::from(shape.grid_h()) {
                for bx in 0..usize::from(shape.grid_w()) {
                    let tx = ((bx as f32 + 0.5) * block as f32) / w as f32 * 2.0 - 1.0;
                    let ty = 1.0 - ((by as f32 + 0.5) * block as f32) / h as f32 * 2.0;
                    let fx = ex + tx * fg_z;
                    let fy = ty * fg_z;
                    if (-0.12..=0.12).contains(&fx) && (-0.12..=0.12).contains(&fy) {
                        inv[shape.index(eye, bx, by)] = 1.0 / fg_z;
                    }
                }
            }
        }
        let depth = DepthField::from_parts(shape, inv).unwrap();
        let wire = WireDepth::new(&depth, shape);
        let qdepth = wire.field();
        let field = MotionField::zeroed(shape);
        let moved = [0.05, 0.0, 0.0];
        let truth = render([-ipd * 0.5 + moved[0], 0.0, 0.0]);

        // Run V2 on GPU (no inpaint)
        *host.head.borrow_mut() = Some((wire.clone(), tan, moved));
        host.v3.set(None);
        let (gpu_v2, v2_us) = host.warp([&left_src, &right_src], &field, 0.0);

        // Run V3 on GPU (depth-cut + stereo other-eye inpaint)
        host.v3.set(Some(V3Shift {
            ipd_m: ipd,
            depth_cut_threshold: snail_ssw::DEFAULT_DEPTH_CUT_THRESHOLD,
            depth_gate_tolerance: snail_ssw::DEFAULT_DEPTH_GATE_TOLERANCE,
            stick_rotation: [[0.0; 3]; 2],
            source_eyes: Some((
                [[-ipd * 0.5, 0.0, 0.0], [ipd * 0.5, 0.0, 0.0]],
                [Quat::IDENTITY; 2],
            )),
            direct_hands: false,
        }));
        let (gpu_v3, v3_us) = host.warp([&left_src, &right_src], &field, 0.0);

        // Compare GPU V3 with CPU V3 reference and ground truth
        let head = HeadMotion {
            depth: &qdepth,
            intrinsics: k,
            translation: moved,
        };
        let cpu_mesh = EyeMesh::new_v3(
            &field,
            0,
            [w, h],
            1.0,
            0.0,
            &head,
            None,
            snail_ssw::DEFAULT_DEPTH_CUT_THRESHOLD,
            [0.0; 3],
        );
        let (cpu_v3, stats) = snail_ssw::draw_mesh_inpainted(
            left_src.view(),
            &cpu_mesh,
            &snail_ssw::InpaintContext {
                depth: &qdepth,
                eye: 0,
                intrinsics: k,
                head_moved: moved,
                stick_rotation: [0.0; 3],
                other_eye: Some((right_src.view(), k, [ipd - moved[0], 0.0, 0.0])),
                history: None,
                depth_gate_tolerance: snail_ssw::DEFAULT_DEPTH_GATE_TOLERANCE,
            },
        );
        let diff = mean_abs_diff(gpu_v3[0].view(), cpu_v3.view());
        let psnr_v2 = snail_ssw::psnr(truth.view(), gpu_v2[0].view(), 16);
        let psnr_v3 = snail_ssw::psnr(truth.view(), gpu_v3[0].view(), 16);
        eprintln!(
            "{}: V3 GPU vs CPU mean diff={diff:.3} levels, GPU V2={psnr_v2:.2} dB ({v2_us:?} µs) -> V3={psnr_v3:.2} dB ({v3_us:?} µs), holes={stats:?}",
            host.name
        );
        assert!(
            diff < 2.0,
            "GPU V3 diverged from CPU reference: mean diff {diff:.3}"
        );
        assert!(
            stats.filled_other_eye > stats.holes / 2,
            "expected stereo other-eye to fill majority of holes: {stats:?}"
        );
        assert!(
            psnr_v3 > psnr_v2 + 0.8,
            "GPU V3 should beat GPU V2 on disocclusion: v2={psnr_v2:.2} dB, v3={psnr_v3:.2} dB"
        );
    }

    #[test]
    fn gpu_v3_stick_turn_rotation_matches_cpu_reference() {
        let Some(host) = Host::new() else {
            eprintln!("skipping GPU stick-turn test: no Vulkan graphics device");
            return;
        };
        let (w, h) = (192usize, 192usize);
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let k = EyeIntrinsics::symmetric(1.0, w, h);
        let tan = [k.tan_left, k.tan_right, k.tan_up, k.tan_down];
        let tex = textured(w, h, [0.0, 0.0], 7);
        let depth = DepthField::from_parts(shape, vec![0.4; shape.blocks()]).unwrap();
        let wire = WireDepth::new(&depth, shape);
        let qdepth = wire.field();
        let field = MotionField::zeroed(shape);
        let stick_rot = [0.0, 0.08, 0.0]; // ~4.6 deg smooth-turn yaw
        let ipd = 0.064_f32;

        *host.head.borrow_mut() = Some((wire, tan, [0.0; 3]));
        host.v3.set(Some(V3Shift {
            ipd_m: ipd,
            depth_cut_threshold: snail_ssw::DEFAULT_DEPTH_CUT_THRESHOLD,
            depth_gate_tolerance: snail_ssw::DEFAULT_DEPTH_GATE_TOLERANCE,
            stick_rotation: [stick_rot; 2],
            source_eyes: None,
            direct_hands: false,
        }));
        let (gpu_out, gpu_us) = host.warp([&tex, &tex], &field, 0.0);

        let head = HeadMotion {
            depth: &qdepth,
            intrinsics: k,
            translation: [0.0; 3],
        };
        let cpu_mesh = EyeMesh::new_v3(
            &field,
            0,
            [w, h],
            1.0,
            0.0,
            &head,
            None,
            snail_ssw::DEFAULT_DEPTH_CUT_THRESHOLD,
            stick_rot,
        );
        let (cpu_out, _) = snail_ssw::draw_mesh_inpainted(
            tex.view(),
            &cpu_mesh,
            &snail_ssw::InpaintContext {
                depth: &qdepth,
                eye: 0,
                intrinsics: k,
                head_moved: [0.0; 3],
                stick_rotation: stick_rot,
                other_eye: Some((tex.view(), k, [ipd, 0.0, 0.0])),
                history: None,
                depth_gate_tolerance: snail_ssw::DEFAULT_DEPTH_GATE_TOLERANCE,
            },
        );
        let diff = mean_abs_diff(gpu_out[0].view(), cpu_out.view());
        let unwarped_diff = mean_abs_diff(gpu_out[0].view(), tex.view());
        eprintln!(
            "{}: stick-turn GPU vs CPU mean diff={diff:.3} levels (vs unwarped {unwarped_diff:.2}), gpu={gpu_us:?} µs",
            host.name
        );
        assert!(unwarped_diff > 10.0, "stick yaw did not warp image");
        assert!(
            diff < 2.0,
            "GPU stick-turn diverged from CPU reference: mean diff {diff:.3}"
        );
    }

    #[test]
    fn gpu_v3_temporal_history_fills_vertical_disocclusion() {
        let Some(host) = Host::new() else {
            eprintln!("skipping GPU temporal history test: no Vulkan graphics device");
            return;
        };
        // 640x480 with 16-px motion blocks -> 20x15 WireDepth (32-px) grid.
        // An 8 cm vertical bob moves the foreground card by ~43 px (> 1 WireDepth block),
        // opening a vertical disocclusion stripe that horizontal stereo IPD cannot see.
        let (w, h) = (640usize, 480usize);
        let block = 16usize;
        let shape =
            FieldShape::new(2, (w / block) as u8, (h / block) as u8, block as u8, 2).unwrap();
        let k = EyeIntrinsics::symmetric(1.0, w, h);
        let tan = [k.tan_left, k.tan_right, k.tan_up, k.tan_down];
        let ipd = 0.064_f32;
        let bg_z = 3.0_f32;
        let fg_z = 0.45_f32;
        let bob_m = -0.08_f32;

        let render = |eye_pos: [f32; 3]| -> Plane {
            Plane::from_fn(w, h, |x, y| {
                let tx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
                let ty = 1.0 - (y as f32 + 0.5) / h as f32 * 2.0;
                let fx = eye_pos[0] + tx * fg_z;
                let fy = eye_pos[1] + ty * fg_z;
                // Wide horizontal bar so the other eye is ALSO occluded underneath!
                if (-0.30..=0.30).contains(&fx) && (-0.08..=0.08).contains(&fy) {
                    235
                } else {
                    // Horizontal stripes on the background so vertical reveal is unambiguous.
                    let by = ((eye_pos[1] + ty * bg_z) * 6.0).floor() as i32;
                    if by.rem_euclid(2) == 0 {
                        45
                    } else {
                        175
                    }
                }
            })
            .unwrap()
        };

        let make_depth = |y_off: f32| -> WireDepth {
            let mut inv = vec![1.0 / bg_z; shape.blocks()];
            for eye in 0..2 {
                let ex = if eye == 0 { -ipd * 0.5 } else { ipd * 0.5 };
                for by in 0..usize::from(shape.grid_h()) {
                    for bx in 0..usize::from(shape.grid_w()) {
                        let tx = ((bx as f32 + 0.5) * block as f32) / w as f32 * 2.0 - 1.0;
                        let ty = 1.0 - ((by as f32 + 0.5) * block as f32) / h as f32 * 2.0;
                        let fx = ex + tx * fg_z;
                        let fy = y_off + ty * fg_z;
                        if (-0.30..=0.30).contains(&fx) && (-0.08..=0.08).contains(&fy) {
                            inv[shape.index(eye, bx, by)] = 1.0 / fg_z;
                        }
                    }
                }
            }
            let d = DepthField::from_parts(shape, inv).unwrap();
            WireDepth::new(&d, shape)
        };

        // Frame 1 (lower head, y = -8 cm): sees the background stripes UNDER the bar.
        // Frame 2 (head at y = 0) warped down by -8 cm: vertical hole opens underneath
        // the wide bar where stereo IPD is also occluded, so Tier 2 temporal history
        // blitted from Frame 1 fills it on the GPU!
        let f1_l = render([-ipd * 0.5, bob_m, 0.0]);
        let f1_r = render([ipd * 0.5, bob_m, 0.0]);
        let f2_l = render([-ipd * 0.5, 0.0, 0.0]);
        let f2_r = render([ipd * 0.5, 0.0, 0.0]);
        let d1 = make_depth(bob_m);
        let d2 = make_depth(0.0);
        let field = MotionField::zeroed(shape);

        let device = &host.device;
        let (sw, sh) = (2 * w as u32, h as u32);
        let layer = |l| vk::ImageSubresourceLayers {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: l,
            layer_count: 1,
        };
        let barrier = |image, old, new, src, dst, layers| {
            vk::ImageMemoryBarrier::default()
                .src_access_mask(src)
                .dst_access_mask(dst)
                .old_layout(old)
                .new_layout(new)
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
        // SAFETY: isolated test resources on live test device.
        let (out_with_hist, out_no_hist) = unsafe {
            let (source, source_mem) = host.image(
                sw,
                sh,
                1,
                vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::TRANSFER_SRC,
            );
            let source_view = device
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(source)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(host.format.get())
                        .subresource_range(COLOR_LAYER_RANGE(0)),
                    None,
                )
                .unwrap();
            let (target, target_mem) = host.image(
                w as u32,
                h as u32,
                2,
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            );
            let bytes = u64::from(sw * sh * 4);
            let (staging, staging_mem, mapped) = host.buffer(bytes);
            let pixels = std::slice::from_raw_parts_mut(mapped, bytes as usize);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(host.family),
                    None,
                )
                .unwrap();
            let cmd = device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .command_buffer_count(1),
                )
                .unwrap()[0];

            let mut run_step = |program: &mut SswWarpProgram,
                                source_id: u64,
                                eyes: [&Plane; 2],
                                depth: &WireDepth,
                                moved: [f32; 3],
                                eye_y: f32|
             -> Plane {
                for y in 0..h {
                    for x in 0..2 * w {
                        let e = x / w;
                        let v = eyes[e].view().at(x % w, y);
                        let i = (y * 2 * w + x) * 4;
                        pixels[i..i + 4].copy_from_slice(&[v, v, v, 255]);
                    }
                }
                device
                    .reset_command_pool(pool, vk::CommandPoolResetFlags::empty())
                    .unwrap();
                device
                    .begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                    .unwrap();
                device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier(
                        source,
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::AccessFlags::empty(),
                        vk::AccessFlags::TRANSFER_WRITE,
                        1,
                    )],
                );
                device.cmd_copy_buffer_to_image(
                    cmd,
                    staging,
                    source,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(layer(0))
                        .image_extent(vk::Extent3D {
                            width: sw,
                            height: sh,
                            depth: 1,
                        })],
                );
                device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier(
                        source,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        vk::AccessFlags::TRANSFER_WRITE,
                        vk::AccessFlags::TRANSFER_READ,
                        1,
                    )],
                );
                let src = WarpSource {
                    source_id: 1,
                    frame_revision: source_id,
                    image: source,
                    image_view: source_view,
                    extent: vk::Extent2D {
                        width: sw,
                        height: sh,
                    },
                    eye_x: [(0, w as i32), (w as i32, sw as i32)],
                    foveation: None,
                };
                let head = HeadShift {
                    depth,
                    tan: [tan; 2],
                    moved: [moved; 2],
                    hands: None,
                    v3: Some(V3Shift {
                        ipd_m: ipd,
                        depth_cut_threshold: snail_ssw::DEFAULT_DEPTH_CUT_THRESHOLD,
                        depth_gate_tolerance: snail_ssw::DEFAULT_DEPTH_GATE_TOLERANCE,
                        stick_rotation: [[0.0; 3]; 2],
                        source_eyes: Some((
                            [[-ipd * 0.5, eye_y, 0.0], [ipd * 0.5, eye_y, 0.0]],
                            [Quat::IDENTITY; 2],
                        )),
                        direct_hands: false,
                    }),
                };
                program
                    .record(cmd, 0, src, &field, 0.0, Some(head))
                    .unwrap();
                device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier(
                        target,
                        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                        vk::AccessFlags::TRANSFER_READ,
                        2,
                    )],
                );
                device.cmd_copy_image_to_buffer(
                    cmd,
                    target,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    staging,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(layer(0))
                        .image_extent(vk::Extent3D {
                            width: w as u32,
                            height: h as u32,
                            depth: 1,
                        })],
                );
                device.end_command_buffer(cmd).unwrap();
                let cmds = [cmd];
                device
                    .queue_submit(
                        host.queue,
                        &[vk::SubmitInfo::default().command_buffers(&cmds)],
                        vk::Fence::null(),
                    )
                    .unwrap();
                device.queue_wait_idle(host.queue).unwrap();
                Plane::from_fn(w, h, |x, y| pixels[(y * w + x) * 4]).unwrap()
            };

            // Program A: Frame 1 populates history, then Frame 2 bobs down -6 cm using it.
            let mut prog_hist = SswWarpProgram::new(
                device,
                &host.memory,
                host.format.get(),
                vk::Extent2D {
                    width: w as u32,
                    height: h as u32,
                },
                &[target],
                vk::Filter::LINEAR,
                None,
            )
            .unwrap();
            let _ = run_step(&mut prog_hist, 1, [&f1_l, &f1_r], &d1, [0.0; 3], bob_m);
            let with_hist = run_step(
                &mut prog_hist,
                2,
                [&f2_l, &f2_r],
                &d2,
                [0.0, bob_m, 0.0],
                0.0,
            );

            // Program B: Fresh program with NO history, Frame 2 bobs down.
            let mut prog_cold = SswWarpProgram::new(
                device,
                &host.memory,
                host.format.get(),
                vk::Extent2D {
                    width: w as u32,
                    height: h as u32,
                },
                &[target],
                vk::Filter::LINEAR,
                None,
            )
            .unwrap();
            let no_hist = run_step(
                &mut prog_cold,
                2,
                [&f2_l, &f2_r],
                &d2,
                [0.0, bob_m, 0.0],
                0.0,
            );

            drop(prog_hist);
            drop(prog_cold);
            device.destroy_command_pool(pool, None);
            device.destroy_buffer(staging, None);
            device.free_memory(staging_mem, None);
            device.destroy_image(target, None);
            device.free_memory(target_mem, None);
            device.destroy_image_view(source_view, None);
            device.destroy_image(source, None);
            device.free_memory(source_mem, None);
            (with_hist, no_hist)
        };

        let psnr_cold = snail_ssw::psnr(f1_l.view(), out_no_hist.view(), 16);
        let psnr_hist = snail_ssw::psnr(f1_l.view(), out_with_hist.view(), 16);
        eprintln!(
            "{}: vertical bob GPU history PSNR: cold={psnr_cold:.2} dB -> with_history={psnr_hist:.2} dB",
            host.name
        );
        assert!(
            psnr_hist > psnr_cold + 0.5,
            "GPU ¼-res ping-pong temporal history should improve vertical disocclusion: cold={psnr_cold:.2} dB vs hist={psnr_hist:.2} dB"
        );
    }

    #[test]
    fn gpu_watertight_reflex2_never_tears_on_closeup_depth_or_stick_turn() {
        let Some(host) = Host::new() else {
            eprintln!("skipping GPU watertight Reflex-2 test: no Vulkan graphics device");
            return;
        };
        // Smooth close-up object (0.33 m -> 0.5 m) with a steep depth gradient
        // plus noisy single-block `attached` flags and smooth-turn stick rotation.
        // With `depth_cut_threshold: 0.0` (live Quest Reflex-2 default), the mesh
        // must remain 100% watertight with zero background hole leakage.
        let (w, h) = (320usize, 240usize);
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        let k = EyeIntrinsics::symmetric(1.0, w, h);
        let tan = [k.tan_left, k.tan_right, k.tan_up, k.tan_down];
        let raw_tex = textured(w, h, [0.0, 0.0], 19);
        // Remap to [40..167] so any zero/black tear or out-of-range pixel is unmistakable.
        let tex = Plane::from_fn(w, h, |x, y| 40 + raw_tex.view().at(x, y) / 2).unwrap();
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        let mut inv = vec![0.35_f32; shape.blocks()];
        for eye in 0..2 {
            for by in 0..gh {
                for bx in 0..gw {
                    let idx = shape.index(eye, bx, by);
                    if (4..12).contains(&bx) && (3..12).contains(&by) {
                        // Sloping close-up surface (2.0..3.4 1/m, >0.28 per block).
                        inv[idx] = 2.0 + (bx - 4) as f32 * 0.2;
                    }
                }
            }
        }
        let depth = DepthField::from_parts(shape, inv).unwrap();
        let field = MotionField::zeroed(shape);
        let wire_base = WireDepth::new(&depth, shape);
        let mut wire_bytes =
            snail_ssw::encode_with_depth(&field, &wire_base, snail_ssw::Encoding::Raw);
        // Flip scattered head-attached bits in the wire tail to ensure single
        // noisy attached blocks never detach into floating squares.
        let tail = wire_bytes.len();
        wire_bytes[tail - 3] = 0x55;
        let (_, wire) =
            snail_ssw::decode_with_depth(shape, snail_ssw::Encoding::Raw, &wire_bytes).unwrap();
        assert!(wire.blocks().any(|(_, attached)| attached));
        let moved = [0.04, -0.01, 0.0];
        let stick_rot = [0.0, 0.06, 0.0];
        *host.head.borrow_mut() = Some((wire, tan, moved));
        host.v3.set(Some(V3Shift {
            ipd_m: 0.064,
            depth_cut_threshold: 0.0,
            depth_gate_tolerance: snail_ssw::DEFAULT_DEPTH_GATE_TOLERANCE,
            stick_rotation: [stick_rot; 2],
            source_eyes: None,
            direct_hands: false,
        }));
        let (gpu_out, gpu_us) = host.warp([&tex, &tex], &field, 0.0);
        // Verify warp actually displaced pixels (parallax + stick rotation) and
        // stayed strictly within source intensity bounds with zero tear holes.
        let diff_from_src = mean_abs_diff(gpu_out[0].view(), tex.view());
        assert!(
            diff_from_src > 5.0,
            "watertight Reflex-2 warp must move image: diff={diff_from_src:.2}"
        );
        let out_of_range = (24..h - 24)
            .flat_map(|y| (24..w - 24).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let v = gpu_out[0].view().at(x, y);
                !(30..=180).contains(&v)
            })
            .count();
        eprintln!(
            "{}: watertight Reflex-2 GPU: diff={diff_from_src:.2}, out_of_range={out_of_range}, gpu={gpu_us:?} µs",
            host.name
        );
        assert_eq!(
            out_of_range, 0,
            "unexpected tear/hole pixels in watertight warp: {out_of_range}"
        );
    }

    #[test]
    fn gpu_hands_never_overwrite_static_menu_anchors() {
        let Some(host) = Host::new() else {
            eprintln!("skipping GPU static menu anchor protection test: no Vulkan graphics device");
            return;
        };
        let (w, h) = (256, 176);
        let eyes = [
            textured(w, h, [0.0, 0.0], 31),
            textured(w, h, [0.0, 0.0], 32),
        ];
        let shape = FieldShape::covering(2, w, h, 16, 2).unwrap();
        // Every block is a sharp static menu anchor ([0, 0], confidence 3).
        let mut field = MotionField::zeroed(shape);
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        for eye in 0..2 {
            for by in 0..gh {
                for bx in 0..gw {
                    field.set(eye, bx, by, [0, 0], 3);
                }
            }
        }
        // Build a HandField that erroneously claims blocks in the middle of the
        // static menu and tries to twist them by 25 deg.
        let (_, depth, hands) = field_with_hands(shape);
        let head = (([0.0, 1.6, 0.0], Quat::IDENTITY), 0.064);
        let twist = Quat::from_axis_angle([0.0, 0.0, 1.0], 25.0_f32.to_radians());
        let grip = |x: f32, y: f32, q| ([x, y, -0.4], q);
        let grips = [
            Some([grip(-0.15, 1.5, Quat::IDENTITY), grip(-0.08, 1.55, twist)]),
            Some([grip(0.15, 1.5, Quat::IDENTITY), grip(0.08, 1.55, twist)]),
        ];
        host.head.replace(Some((depth, TAN, [0.0; 3])));
        host.hands.replace(Some((hands, head, grips)));
        host.v3.set(None);
        let (gpu, _) = host.warp([&eyes[0], &eyes[1]], &field, 0.5);
        host.hands.replace(None);
        host.head.replace(None);
        for eye in 0..2 {
            let mad = mean_abs_diff(gpu[eye].view(), eyes[eye].view());
            assert!(
                mad < 0.05,
                "static menu anchors must never be twisted by HandField: eye {eye} mad={mad:.3}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eyes_move_from_where_the_frame_appeared() {
        let mut shown = ShownEyes::default();
        let up = [0.0, 1.0, 0.0];
        let left = Quat::from_axis_angle(up, std::f32::consts::FRAC_PI_2);
        let eyes = |x: f32| [[x - 0.03, 1.6, 0.0], [x + 0.03, 1.6, 0.0]];
        assert_eq!(shown.moved(7, eyes(0.0), [left; 2]), [[0.0; 3]; 2]);
        // Looking left (−x), a step towards −x goes forward (−z).
        for v in shown.moved(7, eyes(-0.01), [left; 2]) {
            assert!((v[2] + 0.01).abs() < 1e-5 && v[0].abs() < 1e-5, "{v:?}");
        }
        // Another frame starts over, and a jump of the tracking is not a step.
        assert_eq!(shown.moved(8, eyes(-0.01), [left; 2]), [[0.0; 3]; 2]);
        assert_eq!(shown.moved(8, eyes(1.0), [left; 2]), [[0.0; 3]; 2]);
        assert_eq!(shown.moved(8, eyes(1.01), [left; 2]), [[0.0; 3]; 2]);
    }

    /// The game stopped and the head walks away: the world goes with it at
    /// first, then slows down, and never jumps.
    #[test]
    fn eyes_far_from_a_stopped_frame_slow_down_smoothly() {
        let mut shown = ShownEyes::default();
        let still = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.0);
        let mut last = 0.0;
        for step in 0..200 {
            let x = step as f32 * 0.01;
            let [eye, _] = shown.moved(1, [[x, 1.6, 0.0]; 2], [still; 2]);
            if x <= EYE_REACH {
                assert!((eye[0] - x).abs() < 1e-5, "{x}: {eye:?}");
            }
            assert!(
                eye[0] >= last - 1e-6 && eye[0] - last <= 0.0101,
                "{x}: {eye:?}"
            );
            last = eye[0];
        }
        assert!(last < 2.0 * EYE_REACH + 1e-4 && last > 1.9 * EYE_REACH);
    }
}
