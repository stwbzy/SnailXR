//! HSAA GPU kernel (HSAA-3), Rust compiled to SPIR-V with rust-gpu.
//!
//! One invocation per output pixel of one eye. All the math is
//! `snail_hsaa_kernel::reconstruct`, the same function the CPU reference in
//! `snail-hsaa` runs; this file only binds resources to its traits.
//!
//! Bindings (descriptor set 0):
//! 0. Storage buffer: `GpuFrame` (the frame's `Params` and where the eye
//!    sits in the source texture).
//! 1. Sampled image: the texture the game submitted, read with `texelFetch`
//!    (an sRGB format decodes to linear light on the way, like sampling).
//! 2. Combined image sampler `rgba16f`: last frame's output (rgb,
//!    accumulated weight in alpha), sampled with 5 hardware bilinear taps.
//! 3. Storage image `rgba16f`: this frame's output, same layout; the next
//!    frame's history, and what the stream compositor samples 1:1 (it only
//!    reads rgb).
//! 4. Storage buffer: motion grid, `vec4` per block (vx, vy, confidence, 0).
//!
//! `hsaa_nv12_cs` (see [`nv12`]) also writes the stream's planes: bindings 5
//! (`r8` luma) and 6 (`rg8` chroma) and a push constant [`nv12::Push`].
//!
//! Built by `tools/compile_hsaa_shader.sh` into
//! `crates/snail-gpu/assets/hsaa.spv`.

#![cfg_attr(target_arch = "spirv", no_std)]

mod motion;
pub use motion::*;
mod nv12;
pub use nv12::*;

use snail_hsaa_kernel::{
    reconstruct, GpuFrame, History, Math, MotionBlocks, MotionSample, Texels, Weighted, V2, V3,
};
use spirv_std::glam::{IVec2, UVec2, UVec3, Vec2, Vec4};
use spirv_std::image::SampledImage;
use spirv_std::num_traits::Float;
use spirv_std::{spirv, Image};

/// Workgroup side: 8×8 invocations.
pub const GROUP: u32 = 8;

pub(crate) type SourceImage = Image!(2D, type = f32, sampled);
pub(crate) type HistorySampledImage = SampledImage<SourceImage>;
pub(crate) type OutputImage = Image!(2D, format = rgba16f, sampled = false);

pub(crate) struct GpuMath;

impl Math for GpuMath {
    #[inline]
    fn floor(x: f32) -> f32 {
        Float::floor(x)
    }
    #[inline]
    fn sqrt(x: f32) -> f32 {
        Float::sqrt(x)
    }
    #[inline]
    fn exp(x: f32) -> f32 {
        Float::exp(x)
    }
    #[inline]
    fn quantize_half(x: f32) -> f32 {
        x
    }
}

/// The eye's render inside the submitted texture.
pub(crate) struct Source<'a> {
    pub(crate) image: &'a SourceImage,
    pub(crate) x0: i32,
    pub(crate) y0: i32,
    pub(crate) step_x: i32,
    pub(crate) step_y: i32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Texels for Source<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }
    #[inline]
    fn height(&self) -> u32 {
        self.height
    }
    #[inline]
    fn fetch(&self, x: u32, y: u32) -> V3 {
        let v: Vec4 = self.image.fetch(IVec2::new(
            self.x0.wrapping_add(self.step_x.wrapping_mul(x as i32)),
            self.y0.wrapping_add(self.step_y.wrapping_mul(y as i32)),
        ));
        V3::new(v.x, v.y, v.z)
    }
}

/// Last frame's output (rgb, accumulated weight in alpha), hardware-filtered.
/// Plain fields beside the image reference: a nested struct there is not legal
/// SPIR-V.
struct HistoryImage<'a> {
    image: &'a HistorySampledImage,
    width: u32,
    height: u32,
    inv_w: f32,
    inv_h: f32,
}

impl History for HistoryImage<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.width
    }
    #[inline]
    fn height(&self) -> u32 {
        self.height
    }
    #[inline]
    fn sample_bilinear(&self, x: f32, y: f32) -> Weighted {
        let v: Vec4 = self
            .image
            .sample_by_lod(Vec2::new(x * self.inv_w, y * self.inv_h), 0.0);
        Weighted {
            color: V3::new(v.x, v.y, v.z),
            weight: v.w,
        }
    }
}

/// The motion grid as a `vec4`-per-block buffer.
struct Motion<'a> {
    data: &'a [Vec4],
    grid_w: u32,
    grid_h: u32,
    block_px: f32,
}

impl MotionBlocks for Motion<'_> {
    #[inline]
    fn grid_w(&self) -> u32 {
        self.grid_w
    }
    #[inline]
    fn grid_h(&self) -> u32 {
        self.grid_h
    }
    #[inline]
    fn block_px(&self) -> f32 {
        self.block_px
    }
    #[inline]
    fn block(&self, bx: u32, by: u32) -> MotionSample {
        // SAFETY: the kernel only reads blocks inside the grid, and the host
        // sizes the buffer to hold it.
        let v = unsafe { *self.data.get_unchecked((by * self.grid_w + bx) as usize) };
        MotionSample {
            vector: V2::new(v.x, v.y),
            confidence: v.z,
            activity: v.w,
        }
    }
}

#[spirv(compute(threads(8, 8)))]
pub fn hsaa_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &GpuFrame,
    #[spirv(descriptor_set = 0, binding = 1)] source: &SourceImage,
    #[spirv(descriptor_set = 0, binding = 2)] history_in: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 3)] output: &OutputImage,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 4)] motion: &[Vec4],
) {
    let x = id.x;
    let y = id.y;
    let params = &frame.params;
    let ow = params.output_width;
    let oh = params.output_height;
    if x >= ow || y >= oh {
        return;
    }
    let render = Source {
        image: source,
        x0: frame.source.x0,
        y0: frame.source.y0,
        step_x: frame.source.step_x,
        step_y: frame.source.step_y,
        width: params.to_render.to.width as u32,
        height: params.to_render.to.height as u32,
    };
    let history = HistoryImage {
        image: history_in,
        width: ow,
        height: oh,
        inv_w: 1.0 / ow as f32,
        inv_h: 1.0 / oh as f32,
    };
    let motion_grid = Motion {
        data: motion,
        grid_w: params.motion_grid_w,
        grid_h: params.motion_grid_h,
        block_px: params.motion_block_px,
    };
    let p = reconstruct::<GpuMath, _, _, _>(params, x, y, &render, &history, &motion_grid);
    // SAFETY: (x, y) is inside the output image, which nothing else
    // accesses during the dispatch.
    unsafe {
        output.write(
            UVec2::new(x, y),
            Vec4::new(p.color.x, p.color.y, p.color.z, p.weight),
        );
    }
}
