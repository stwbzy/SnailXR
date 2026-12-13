//! HSAA per-pixel reconstruction: the single copy of the math, shared by the
//! CPU reference ([`snail-hsaa`]) and the GPU kernel (`tools/hsaa-shader`,
//! compiled to SPIR-V with rust-gpu). Both call [`reconstruct`] for every
//! output pixel, so they cannot drift apart.
//!
//! Written for both targets at once: `no_std`, no dependencies, no `Option`,
//! no closures, no indexed local arrays (scratch memory on a GPU), no
//! `clamp`/`assert` (each is a panic branch on the GPU), vectors as plain
//! structs, and the few transcendental
//! functions (`floor`, `sqrt`, `exp`) supplied by the caller through
//! [`Math`] (`std` on the CPU, `spirv-std` on the GPU). Images, history and
//! motion are reached through small traits ([`Texels`], [`History`],
//! [`MotionBlocks`]) that each side implements over its own storage.
//!
//! What the steps do and why is documented in `snail-hsaa`'s `accumulate`
//! module and in `docs/plans/HSAA_PLAN.md`. Ideas from public literature on
//! temporal anti-aliasing; no code from any existing upscaler was used.

#![no_std]

mod geometry;
mod half;
mod motion;
mod pixel;
mod sample;
mod source;
mod vec;

pub use geometry::{Intrinsics, Mapped, Mat3, Projection};
pub use half::half;
pub use motion::{
    motion_activity, motion_at, motion_grid_geometry, MotionBlocks, MotionFrame,
    MotionGridGeometry, MotionSample, NoMotion,
};
pub use pixel::{reconstruct, Params, Pixel};
pub use sample::{
    bilinear_weight, bilinear_weighted, catmull_rom, history_sample, history_sample_adaptive,
    observe, observe_directed, observe_native, texel, History, Observation, Texels, Weighted,
    WeightedTexels,
};
pub use source::{GpuFrame, SourceRegion};
pub use vec::{from_perceptual, rgb_to_ycocg, to_perceptual, ycocg_to_rgb, V2, V3};

/// The transcendental functions the kernel needs, supplied by the target.
pub trait Math {
    /// Largest integer not greater than `x`.
    fn floor(x: f32) -> f32;
    /// Square root (`x ≥ 0`).
    fn sqrt(x: f32) -> f32;
    /// `e^x`.
    fn exp(x: f32) -> f32;
    /// Rounds `x` to IEEE-754 half precision (`f16`). CPU keeps software
    /// [`half`] for parity; GPU overrides to identity because `rgba16f`
    /// `imageStore` already converts in hardware.
    #[inline]
    fn quantize_half(x: f32) -> f32 {
        crate::half(x)
    }
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
pub(crate) struct TestMath;

#[cfg(test)]
impl Math for TestMath {
    fn floor(x: f32) -> f32 {
        x.floor()
    }
    fn sqrt(x: f32) -> f32 {
        x.sqrt()
    }
    fn exp(x: f32) -> f32 {
        x.exp()
    }
}
