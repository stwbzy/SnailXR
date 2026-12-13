//! HSAA fused with the compositor's NV12 conversion (plan NQ-8a, O4):
//! one invocation per 2×2 block of one eye. It reconstructs the four output
//! pixels like [`crate::hsaa_cs`], keeps them as history, and writes their
//! luma and shared chroma straight into the stream's planes, so
//! `dynamic_sbs_nv12.comp` does not read the history back.
//!
//! Only for frames where that shader would copy the reconstruction 1:1: no
//! sharpening, fade, grid, overlay, skybox, cursor or foveated warp. The
//! colour math mirrors that shader; `snail-gpu` checks both give the same
//! planes.

use crate::{GpuMath, HistoryImage, HistorySampledImage, Motion, OutputImage, Source, SourceImage};
use snail_hsaa_kernel::{reconstruct, GpuFrame};
use spirv_std::glam::{UVec2, UVec3, Vec3, Vec4};
use spirv_std::num_traits::Float;
use spirv_std::{spirv, Image};

pub(crate) type LumaImage = Image!(2D, format = r8, sampled = false);
pub(crate) type ChromaImage = Image!(2D, format = rg8, sampled = false);

/// Push constants of [`hsaa_nv12_cs`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Push {
    /// First column of this eye in the chroma plane.
    pub chroma_x: u32,
    /// 1 when the reconstruction holds linear light and needs the sRGB OETF.
    pub need_oetf: u32,
    /// 0 = 2×2 mean of sRGB, 1 = linear-light mean + luma correction.
    pub chroma_mode: u32,
}

#[spirv(compute(threads(8, 8)))]
pub fn hsaa_nv12_cs(
    #[spirv(global_invocation_id)] id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] frame: &GpuFrame,
    #[spirv(descriptor_set = 0, binding = 1)] source: &SourceImage,
    #[spirv(descriptor_set = 0, binding = 2)] history_in: &HistorySampledImage,
    #[spirv(descriptor_set = 0, binding = 3)] output: &OutputImage,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 4)] motion: &[Vec4],
    #[spirv(descriptor_set = 0, binding = 5)] luma: &LumaImage,
    #[spirv(descriptor_set = 0, binding = 6)] chroma: &ChromaImage,
    #[spirv(push_constant)] push: &Push,
) {
    let params = &frame.params;
    let ow = params.output_width;
    let oh = params.output_height;
    if id.x >= ow / 2 || id.y >= oh / 2 {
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
    let sharp = push.chroma_mode != 0;
    let plane_x = push.chroma_x * 2;
    let mut block = [Vec3::ZERO; 4];
    let mut sum = Vec3::ZERO;
    let mut i = 0;
    while i < 4 {
        let x = id.x * 2 + (i & 1);
        let y = id.y * 2 + (i >> 1);
        let p = reconstruct::<GpuMath, _, _, _>(params, x, y, &render, &history, &motion_grid);
        let color = Vec3::new(p.color.x, p.color.y, p.color.z);
        let at = UVec2::new(x, y);
        // SAFETY: (x, y) is inside the output image and only this invocation
        // writes it.
        unsafe {
            output.write(at, color.extend(p.weight));
        }
        // Converted as stored (half floats), which is what the compositor
        // would read: the sharp luma correction amplifies small differences.
        let stored: Vec4 = output.read(at);
        let srgb = to_srgb(Vec3::new(stored.x, stored.y, stored.z), push.need_oetf);
        if sharp {
            sum += srgb_to_linear(srgb);
            block[(i & 3) as usize] = srgb;
        } else {
            sum += srgb;
            // SAFETY: inside this eye's half of the luma plane, written once.
            unsafe {
                luma.write(UVec2::new(plane_x + x, y), bt709_y(srgb));
            }
        }
        i += 1;
    }
    let mut mean = sum * 0.25;
    if sharp {
        mean = linear_to_srgb(mean);
    }
    let uv = bt709_uv(mean);
    if sharp {
        let mut i = 0;
        while i < 4 {
            let at = UVec2::new(plane_x + id.x * 2 + (i & 1), id.y * 2 + (i >> 1));
            let y = corrected_luma(block[(i & 3) as usize], uv.x, uv.y);
            // SAFETY: as above.
            unsafe {
                luma.write(at, y);
            }
            i += 1;
        }
    }
    // SAFETY: inside this eye's half of the chroma plane, written once.
    unsafe {
        chroma.write(UVec2::new(push.chroma_x + id.x, id.y), uv);
    }
}

fn limit(x: f32, lo: f32, hi: f32) -> f32 {
    x.max(lo).min(hi)
}

fn saturate(c: Vec3) -> Vec3 {
    c.max(Vec3::ZERO).min(Vec3::ONE)
}

fn oetf(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * Float::powf(c, 1.0 / 2.4) - 0.055
    }
}

fn eotf(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        Float::powf((c + 0.055) / 1.055, 2.4)
    }
}

fn linear_to_srgb(c: Vec3) -> Vec3 {
    let c = saturate(c);
    Vec3::new(oetf(c.x), oetf(c.y), oetf(c.z))
}

fn srgb_to_linear(c: Vec3) -> Vec3 {
    Vec3::new(eotf(c.x), eotf(c.y), eotf(c.z))
}

fn to_srgb(c: Vec3, need_oetf: u32) -> Vec3 {
    if need_oetf != 0 {
        linear_to_srgb(c)
    } else {
        saturate(c)
    }
}

const BT709: Vec3 = Vec3::new(0.2126, 0.7152, 0.0722);

fn luma_limited(y: f32) -> f32 {
    limit(
        16.0 / 255.0 + (219.0 / 255.0) * y,
        16.0 / 255.0,
        235.0 / 255.0,
    )
}

fn bt709_y(srgb: Vec3) -> f32 {
    luma_limited(srgb.dot(BT709))
}

fn bt709_uv(srgb: Vec3) -> spirv_std::glam::Vec2 {
    let u = 128.0 / 255.0 + (224.0 / 255.0) * srgb.dot(Vec3::new(-0.114_572_11, -0.385_427_9, 0.5));
    let v = 128.0 / 255.0 + (224.0 / 255.0) * srgb.dot(Vec3::new(0.5, -0.454_152_9, -0.045_847_09));
    spirv_std::glam::Vec2::new(
        limit(u, 16.0 / 255.0, 240.0 / 255.0),
        limit(v, 16.0 / 255.0, 240.0 / 255.0),
    )
}

/// How fast linear light moves with one sRGB channel; 0 when it is clipped.
fn slope(seen: f32, unclipped: f32) -> f32 {
    if unclipped <= 0.0 || unclipped >= 1.0 {
        0.0
    } else if seen <= 0.04045 {
        1.0 / 12.92
    } else {
        2.4 / 1.055 * Float::powf((seen + 0.055) / 1.055, 1.4)
    }
}

/// Luma that gives back the linear luminance of `srgb` once the headset adds
/// the shared chroma of the 2×2 block: one Newton step from plain BT.709 luma.
fn corrected_luma(srgb: Vec3, u: f32, v: f32) -> f32 {
    let cu = (u - 128.0 / 255.0) * (255.0 / 224.0);
    let cv = (v - 128.0 / 255.0) * (255.0 / 224.0);
    let chroma = Vec3::new(1.5748 * cv, -0.187_324 * cu - 0.468_124 * cv, 1.8556 * cu);
    let y = srgb.dot(BT709);
    let raw = Vec3::splat(y) + chroma;
    let seen = saturate(raw);
    let error = (srgb_to_linear(seen) - srgb_to_linear(srgb)).dot(BT709);
    let slopes = Vec3::new(
        slope(seen.x, raw.x),
        slope(seen.y, raw.y),
        slope(seen.z, raw.z),
    );
    luma_limited(limit(y - error / slopes.dot(BT709).max(0.08), 0.0, 1.0))
}
